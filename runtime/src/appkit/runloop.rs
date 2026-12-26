//! The main run loop: SDL events, timers, tasks posted from other threads (main-queue
//! dispatch, performSelectorOnMainThread:) and CFRunLoop sources. The main thread sleeps in
//! SDL_WaitEventTimeout; other threads wake it with an SDL user event.

use super::{Id, Sel, sdl};
use crate::objc::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex};

type Task = Box<dyn FnOnce() + Send>;

static TASKS: Mutex<VecDeque<Task>> = Mutex::new(VecDeque::new());
static START: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
/// True once the main thread pumps SDL; before that, tasks wait for the first iteration.
static PUMPING: AtomicBool = AtomicBool::new(false);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

pub fn now() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

pub fn wake_main() {
    if PUMPING.load(Acquire) && !WAKE_PENDING.swap(true, AcqRel) {
        let mut e = sdl::Event([0; 128]);
        e.0[..4].copy_from_slice(&sdl::EVENT_USER.to_le_bytes());
        unsafe { sdl::SDL_PushEvent(&mut e) };
    }
}

/// Runs `f` on the main thread at its next run loop iteration.
pub fn run_on_main(f: impl FnOnce() + Send + 'static) {
    TASKS.lock().unwrap().push_back(Box::new(f));
    wake_main();
}

pub fn is_main_thread() -> bool {
    crate::objc::system::is_main_thread()
}

/// Runs `f` on the main thread and waits for it (inline when already there).
pub fn run_on_main_sync(f: impl FnOnce() + Send + 'static) {
    if is_main_thread() {
        return f();
    }
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let d = done.clone();
    run_on_main(move || {
        f();
        *d.0.lock().unwrap() = true;
        d.1.notify_all();
    });
    let mut ok = done.0.lock().unwrap();
    while !*ok {
        ok = done.1.wait(ok).unwrap();
    }
}

// ---- timers ---------------------------------------------------------------------------------

pub enum Action {
    Selector { target: Id, selector: Sel, arg: Id },
    Block(Id),
    Callback(extern "C" fn(usize, usize), usize),
}
unsafe impl Send for Action {}

struct Timer {
    fire: f64,
    interval: f64,
    repeats: bool,
    action: Action,
    object: Id,
    valid: Arc<AtomicBool>,
}
unsafe impl Send for Timer {}

static TIMERS: Mutex<Vec<Timer>> = Mutex::new(Vec::new());
/// Work done per probe window (STARLIGHT_DEBUG_INPUT): tasks, timers fired, sources performed.
static STATS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// Schedules a main-thread timer; returns its validity flag (clear it to cancel).
pub fn add_timer(delay: f64, interval: f64, repeats: bool, action: Action, object: Id) -> Arc<AtomicBool> {
    let valid = Arc::new(AtomicBool::new(true));
    TIMERS.lock().unwrap().push(Timer { fire: now() + delay.max(0.0), interval, repeats, action, object, valid: valid.clone() });
    wake_main();
    valid
}

fn fire(action: &Action, object: Id) {
    STATS[1].fetch_add(1, Relaxed);
    match *action {
        Action::Selector { target, selector, arg } => {
            msg1(target, selector, if object != 0 { object } else { arg });
        }
        Action::Block(block) => {
            let invoke: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
            invoke(block, object);
        }
        Action::Callback(f, info) => f(object, info),
    }
}

/// Seconds until the next timer. Asked for right before the wait: what runs before it may set timers (Qt does in its source).
fn next_timer() -> f64 {
    TIMERS.lock().unwrap().iter().filter(|tm| tm.valid.load(Acquire)).map(|tm| tm.fire - now()).fold(f64::INFINITY, f64::min)
}
/// Fires due timers.
fn run_timers() {
    let t = now();
    let due: Vec<(Arc<AtomicBool>, usize)> = {
        let mut timers = TIMERS.lock().unwrap();
        timers.retain(|tm| tm.valid.load(Acquire));
        timers.iter().enumerate().filter(|(_, tm)| tm.fire <= t).map(|(i, tm)| (tm.valid.clone(), i)).collect()
    };
    for (valid, _) in &due {
        let entry = {
            let mut timers = TIMERS.lock().unwrap();
            let Some(i) = timers.iter().position(|tm| Arc::ptr_eq(&tm.valid, valid)) else { continue };
            if timers[i].repeats {
                let tm = &mut timers[i];
                tm.fire = (tm.fire + tm.interval.max(0.0001)).max(t);
                None
            } else {
                Some(timers.remove(i))
            }
        };
        match entry {
            Some(tm) => {
                fire(&tm.action, tm.object);
                if tm.object != 0 {
                    release(tm.object);
                }
            }
            None => {
                // Repeating: fire with the timer still scheduled (it may invalidate itself).
                let action = TIMERS.lock().unwrap().iter().find(|tm| Arc::ptr_eq(&tm.valid, valid)).map(|tm| (clone_action(&tm.action), tm.object));
                if let Some((a, object)) = action {
                    fire(&a, object);
                }
            }
        }
    }
}
fn clone_action(a: &Action) -> Action {
    match *a {
        Action::Selector { target, selector, arg } => Action::Selector { target, selector, arg },
        Action::Block(b) => Action::Block(b),
        Action::Callback(f, i) => Action::Callback(f, i),
    }
}

// ---- CFRunLoop sources ------------------------------------------------------------------------

/// CFRunLoopSourceContext (version 0): { version, info, retain, release, copyDescription,
/// equal, hash, schedule, cancel, perform }.
struct Source {
    info: usize,
    perform: usize,
    signaled: AtomicBool,
}
static SOURCES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn run_sources() {
    let sources = SOURCES.lock().unwrap().clone();
    for src in sources {
        // An earlier one may have taken it away (Qt does when a child process ends).
        if SOURCES.lock().unwrap().contains(&src)
            && let Some(s) = state::<Source>(src)
            && s.signaled.swap(false, AcqRel)
            && s.perform != 0
        {
            let f: extern "C" fn(usize) = unsafe { std::mem::transmute(s.perform) };
            STATS[2].fetch_add(1, Relaxed);
            f(s.info);
        }
    }
}

// ---- CFRunLoop observers and timers (Qt's event loop) -------------------------------------------

pub const ENTRY: usize = 1 << 0;
const BEFORE_SOURCES: usize = 1 << 2;
const BEFORE_WAITING: usize = 1 << 5;
const AFTER_WAITING: usize = 1 << 6;
/// CFRunLoopIsWaiting (kept for desktop programs only).
static WAITING: AtomicBool = AtomicBool::new(false);

struct Observer {
    activities: usize,
    repeats: bool,
    callout: usize,
    info: usize,
}
static OBSERVERS: Mutex<Vec<Id>> = Mutex::new(Vec::new());

/// Calls the observers of one of the run loop's steps.
pub fn run_observers(activity: usize) {
    let all = OBSERVERS.lock().unwrap().clone();
    for obj in all {
        if !OBSERVERS.lock().unwrap().contains(&obj) {
            continue; // an earlier one took it away
        }
        let Some(o) = state::<Observer>(obj).filter(|o| o.activities & activity != 0) else { continue };
        retain(obj);
        if !o.repeats {
            cf_observer_invalidate(obj);
        }
        let call: extern "C" fn(Id, usize, usize) = unsafe { std::mem::transmute(o.callout) };
        call(obj, activity, o.info);
        release(obj);
    }
}
extern "C" fn cf_observer_create(_alloc: usize, activities: usize, repeats: bool, _order: isize, callout: usize, context: *const usize) -> Id {
    let obj = create_instance(class_named("NSObject").unwrap());
    let info = if context.is_null() { 0 } else { unsafe { *context.add(1) } };
    set_state(obj, Observer { activities, repeats, callout, info });
    obj
}
extern "C" fn cf_add_observer(_rl: Id, observer: Id, mode: Id) {
    note_mode(mode);
    let mut all = OBSERVERS.lock().unwrap();
    if !all.contains(&observer) {
        all.push(retain(observer));
    }
}
extern "C" fn cf_observer_invalidate(observer: Id) {
    let gone = {
        let mut all = OBSERVERS.lock().unwrap();
        all.iter().position(|&o| o == observer).map(|i| all.remove(i))
    };
    release(gone.unwrap_or(0));
}
extern "C" fn cf_remove_observer(_rl: Id, observer: Id, _mode: Id) {
    cf_observer_invalidate(observer);
}
extern "C" fn cf_is_waiting(_rl: Id) -> bool {
    WAITING.load(Relaxed)
}
extern "C" fn cf_remove_source(_rl: Id, source: Id, _mode: Id) {
    let gone = {
        let mut all = SOURCES.lock().unwrap();
        all.iter().position(|&s| s == source).map(|i| all.remove(i))
    };
    release(gone.unwrap_or(0));
}
pub extern "C" fn cf_source_invalidate(source: Id) {
    cf_remove_source(0, source, 0);
}

/// CFRunLoopTimer: scheduled once it is added; `fire` is in seconds since 2001, as Apple counts.
struct CfTimer {
    fire: f64,
    interval: f64,
    callout: extern "C" fn(usize, usize),
    info: usize,
    valid: Option<Arc<AtomicBool>>,
}
/// Seconds from now to a CFAbsoluteTime.
fn until(absolute: f64) -> f64 {
    absolute - (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) - 978_307_200.0)
}
extern "C" fn cf_timer_create(_alloc: usize, fire: f64, interval: f64, _flags: usize, _order: isize, callout: extern "C" fn(usize, usize), context: *const usize) -> Id {
    let obj = create_instance(class_named("NSObject").unwrap());
    let info = if context.is_null() { 0 } else { unsafe { *context.add(1) } };
    set_state(obj, CfTimer { fire, interval, callout, info, valid: None });
    obj
}
extern "C" fn cf_add_timer(_rl: Id, timer: Id, mode: Id) {
    note_mode(mode);
    if let Some(t) = state::<CfTimer>(timer).filter(|t| t.valid.is_none()) {
        t.valid = Some(add_timer(until(t.fire), t.interval, t.interval > 0.0, Action::Callback(t.callout, t.info), retain(timer)));
    }
}
extern "C" fn cf_timer_set_next(timer: Id, fire: f64) {
    let Some(t) = state::<CfTimer>(timer) else { return };
    t.fire = fire;
    let Some(valid) = &t.valid else { return };
    if let Some(scheduled) = TIMERS.lock().unwrap().iter_mut().find(|tm| Arc::ptr_eq(&tm.valid, valid)) {
        scheduled.fire = now() + until(fire).max(0.0);
    }
    if !is_main_thread() {
        wake_main();
    }
}
extern "C" fn cf_timer_invalidate(timer: Id) {
    if let Some(valid) = state::<CfTimer>(timer).and_then(|t| t.valid.as_ref()) {
        valid.store(false, Release);
    }
}
extern "C" fn cf_timer_interval(timer: Id) -> f64 {
    state::<CfTimer>(timer).map_or(0.0, |t| t.interval)
}
/// Modes are not told apart: every source and timer runs in all of them.
extern "C" fn cf_ignore() {}

/// One main run loop iteration: tasks, timers, sources, then wait (up to `max_wait` seconds)
/// for SDL events and translate them.
pub fn run_main_once(max_wait: f64) {
    PUMPING.store(true, Release);
    static DEBUG_OPEN: std::sync::Once = std::sync::Once::new();
    if cfg!(feature = "dev") && let Ok(url) = std::env::var("STARLIGHT_DEBUG_WEBVIEW_OPEN")
        && now() - START.get_or_init(now).to_owned() > 8.0
    {
        DEBUG_OPEN.call_once(|| super::webview::debug_open(&url));
    }
    loop {
        let task = TASKS.lock().unwrap().pop_front();
        match task {
            Some(t) => {
                STATS[0].fetch_add(1, Relaxed);
                t()
            }
            None => break,
        }
    }
    let desktop = super::desktop();
    run_timers();
    if desktop {
        run_observers(BEFORE_SOURCES);
    }
    run_sources();
    // A desktop program's web pages go first: what they change is drawn, and what they call is run, before the wait.
    let pages = if desktop { super::webview::pump() } else { None };
    let busy = desktop && {
        run_observers(BEFORE_WAITING);
        super::desk::draw() || SOURCES.lock().unwrap().iter().any(|&s| state::<Source>(s).is_some_and(|s| s.signaled.load(Acquire)))
    };
    let pending = busy || !TASKS.lock().unwrap().is_empty();
    let mut wait = if pending { 0.0 } else { next_timer().min(max_wait).max(0.0) };
    if let Some(soon) = if desktop { pages } else { super::webview::pump() } {
        wait = wait.min(soon); // keep GTK (web views) responsive
    }
    let mut e = sdl::Event([0; 128]);
    WAITING.store(desktop, Relaxed);
    let got = unsafe { sdl::SDL_WaitEventTimeout(&mut e, (wait * 1000.0).ceil() as i32) };
    if desktop {
        WAITING.store(false, Relaxed);
        run_observers(AFTER_WAITING);
    }
    if got {
        handle(&e);
        while unsafe { sdl::SDL_PollEvent(&mut e) } {
            handle(&e);
        }
    }
}

/// STARLIGHT_DEBUG_INPUT=1: how long SDL events wait before we handle them (their SDL
/// timestamp against now), worst case per two seconds. A probe thread also queues a
/// harmless event every 50 ms, so the lag shows even with nobody at the keyboard.
fn probe_input(e: &sdl::Event) -> bool {
    use std::sync::atomic::AtomicU64;
    const PROBE: u32 = sdl::EVENT_USER + 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static MAX: AtomicU64 = AtomicU64::new(0);
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    let on = *ON.get_or_init(|| {
        let on = std::env::var_os("STARLIGHT_DEBUG_INPUT").is_some();
        if on {
            // STARLIGHT_DEBUG_INPUT=poke replays a short script: pointer sweep 12-13 s, click Log In (500,390) at 15 s,
            // click the username field (500,317) at 16 s, type "test" from 17 s (never submitted).
            let poke = cfg!(feature = "dev") && std::env::var("STARLIGHT_DEBUG_INPUT").is_ok_and(|v| v == "poke");
            std::thread::spawn(move || {
                let mut script: Vec<Step> = Vec::new();
                if cfg!(feature = "dev") && poke {
                    for i in 0..50 {
                        // Pointer sweeping across the window 12-13 s (after the idle throttle starts).
                        script.push((12.0 + i as f64 * 0.02, sdl::EVENT_MOUSE_MOTION, [0, 0], (200.0 + i as f32 * 12.0, 500.0)));
                    }
                    // STARLIGHT_POKE_CLICK="x,y;x,y;..." replaces the clicks (one per second from 15 s);
                    // with it, typing happens only when STARLIGHT_POKE_TYPE is set.
                    let custom: Option<Vec<(f32, f32)>> = std::env::var("STARLIGHT_POKE_CLICK").ok().map(|v| {
                        v.split(';')
                            .filter_map(|p| {
                                let (x, y) = p.split_once(',')?;
                                Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?))
                            })
                            .collect()
                    });
                    if custom.is_some() {
                        script.clear();
                    }
                    // STARLIGHT_POKE_TYPE=each types after every click but the first (clicks 2.5 s apart).
                    let each = std::env::var("STARLIGHT_POKE_TYPE").is_ok_and(|v| v == "each");
                    let gap = if each { 2.5 } else { 1.0 };
                    let clicks: Vec<(f64, f32, f32)> = match &custom {
                        Some(list) => list.iter().enumerate().map(|(i, &(x, y))| (15.0 + i as f64 * gap, x, y)).collect(),
                        None => vec![(15.0, 500.0, 390.0), (16.0, 500.0, 317.0)],
                    };
                    let type_at: Vec<f64> = if each { clicks.iter().skip(1).map(|c| c.0 + 0.5).collect() } else { vec![15.0 + clicks.len() as f64 + 0.5] };
                    let typing = custom.is_none() || std::env::var_os("STARLIGHT_POKE_TYPE").is_some();
                    for (t0, x, y) in clicks {
                        script.push((t0, sdl::EVENT_MOUSE_MOTION, [0, 0], (x, y)));
                        script.push((t0 + 0.02, sdl::EVENT_MOUSE_BUTTON_DOWN, [0, 0], (x, y)));
                        script.push((t0 + 0.04, sdl::EVENT_MOUSE_BUTTON_UP, [0, 0], (x, y)));
                    }
                    let typed: &[(u32, u32)] = if typing { &[(23, 0x74), (8, 0x65), (22, 0x73), (23, 0x74)] } else { &[] };
                    for (t0, &(scan, key)) in type_at.iter().flat_map(|&at| typed.iter().enumerate().map(move |(k, c)| (at + k as f64 * 0.4, c))) {
                        script.push((t0, sdl::EVENT_KEY_DOWN, [scan, key], (0.0, 0.0)));
                        script.push((t0 + 0.08, sdl::EVENT_KEY_UP, [scan, key], (0.0, 0.0)));
                    }
                    // STARLIGHT_POKE_KEYS=<letters>: presses each lowercase letter 0.15 s apart from 20 s
                    // (e.g. "iiiiiiiiii" zooms Roblox's camera into first person).
                    for (k, c) in std::env::var("STARLIGHT_POKE_KEYS").unwrap_or_default().bytes().filter(u8::is_ascii_lowercase).enumerate() {
                        let t0 = 20.0 + k as f64 * 0.15;
                        let (scan, key) = (u32::from(c - b'a') + 4, u32::from(c));
                        script.push((t0, sdl::EVENT_KEY_DOWN, [scan, key], (0.0, 0.0)));
                        script.push((t0 + 0.08, sdl::EVENT_KEY_UP, [scan, key], (0.0, 0.0)));
                    }
                }
                // STARLIGHT_POKE_SCRIPT="15 click 500,417; 16 type hello; 17 key ctrl+a; 18 wheel 500,400,-3" replaces it all.
                let custom = std::env::var("STARLIGHT_POKE_SCRIPT").ok().filter(|_| cfg!(feature = "dev") && poke);
                if let Some(text) = &custom {
                    script = poke_script(text);
                }
                script.sort_by(|a, b| a.0.total_cmp(&b.0));
                let start = std::time::Instant::now();
                let mut next = 0;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    let t = start.elapsed().as_secs_f64();
                    let window = if super::desktop() { super::desk::front() } else { super::WINDOWS_BY_SDL.lock().unwrap().first().map_or(0, |w| w.0) };
                    let mut p = sdl::Event([0; 128]);
                    if poke && next < script.len() && t >= script[next].0 && window != 0 {
                        let (_, kind, [scan, key], (x, y)) = script[next];
                        next += 1;
                        p.0[..4].copy_from_slice(&kind.to_le_bytes());
                        p.0[16..20].copy_from_slice(&window.to_le_bytes());
                        if custom.is_some() && (kind == sdl::EVENT_KEY_DOWN || kind == sdl::EVENT_KEY_UP) {
                            // The script carries SDL's modifier bits in `x`.
                            unsafe { sdl::SDL_SetModState(x as u16) };
                            p.0[32..34].copy_from_slice(&(x as u16).to_le_bytes());
                        }
                        if kind == sdl::EVENT_KEY_DOWN || kind == sdl::EVENT_KEY_UP {
                            p.0[24..28].copy_from_slice(&scan.to_le_bytes());
                            p.0[28..32].copy_from_slice(&key.to_le_bytes());
                            p.0[36] = (kind == sdl::EVENT_KEY_DOWN) as u8;
                        } else if kind == sdl::EVENT_MOUSE_WHEEL {
                            p.0[28..32].copy_from_slice(&f32::from_bits(scan).to_le_bytes()); // y; the pointer goes last
                            p.0[36..40].copy_from_slice(&x.to_le_bytes());
                            p.0[40..44].copy_from_slice(&y.to_le_bytes());
                        } else {
                            if kind != sdl::EVENT_MOUSE_MOTION {
                                p.0[24] = 1;
                                p.0[25] = (kind == sdl::EVENT_MOUSE_BUTTON_DOWN) as u8;
                                p.0[26] = 1;
                            }
                            p.0[28..32].copy_from_slice(&x.to_le_bytes());
                            p.0[32..36].copy_from_slice(&y.to_le_bytes());
                        }
                    } else if (t * 1000.0) as u64 % 50 < 5 {
                        p.0[..4].copy_from_slice(&PROBE.to_le_bytes());
                    } else {
                        continue;
                    }
                    unsafe { sdl::SDL_PushEvent(&mut p) };
                }
            });
        }
        on
    });
    if !on {
        return false;
    }
    let t = unsafe { sdl::SDL_GetTicksNS() };
    MAX.fetch_max(t.saturating_sub(e.u64(8)), Relaxed);
    COUNT.fetch_add(1, Relaxed);
    let since = SINCE.load(Relaxed);
    if since == 0 {
        SINCE.store(t, Relaxed);
    } else if t - since > 2_000_000_000 {
        eprintln!(
            "starlight-rt: input lag max {:.1} ms over {} events; main-thread tasks {}, timers {}, sources {}",
            MAX.swap(0, Relaxed) as f64 / 1e6,
            COUNT.swap(0, Relaxed),
            STATS[0].swap(0, Relaxed),
            STATS[1].swap(0, Relaxed),
            STATS[2].swap(0, Relaxed),
        );
        SINCE.store(t, Relaxed);
    }
    e.kind() == PROBE
}

/// One scripted input step: time, SDL event, [scancode, key], (x, y).
type Step = (f64, u32, [u32; 2], (f32, f32));
/// `<seconds> click x,y | move x,y | wheel x,y,dy | type text | key [ctrl+|super+|shift+]letter | f10 - | f11 - | close -`, separated by `;`.
fn poke_script(text: &str) -> Vec<Step> {
    let mut out = Vec::new();
    let mut press = |t: f64, c: u8, mods: u16| {
        let scan = match c {
            b' ' => 44,
            b'0' => 39,
            b'1'..=b'9' => u32::from(c - b'1') + 30,
            _ => u32::from(c - b'a') + 4,
        };
        out.push((t, sdl::EVENT_KEY_DOWN, [scan, u32::from(c)], (f32::from(mods), 0.0)));
        out.push((t + 0.05, sdl::EVENT_KEY_UP, [scan, u32::from(c)], (f32::from(mods), 0.0)));
    };
    let mut pointer = Vec::new();
    for step in text.split(';') {
        let mut words = step.trim().splitn(3, ' ');
        let (Some(at), Some(what), Some(arg)) = (words.next().and_then(|t| t.parse::<f64>().ok()), words.next(), words.next()) else { continue };
        let n: Vec<f32> = arg.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        match (what, &n[..]) {
            ("type", _) => arg.bytes().filter(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b' ')).enumerate().for_each(|(i, c)| press(at + i as f64 * 0.1, c, 0)),
            ("key", _) => {
                let (mods, letter) = arg.rsplit_once('+').unwrap_or(("", arg));
                let mods = [("shift", 0x1), ("ctrl", 0x40), ("super", 0x400)].iter().filter(|m| mods.contains(m.0)).fold(0, |a, m| a | m.1);
                letter.bytes().filter(u8::is_ascii_lowercase).for_each(|c| press(at, c, mods));
                for (bit, scan) in [(0x1, 225), (0x40, 224), (0x400, 227)] {
                    if mods & bit != 0 {
                        pointer.push((at - 0.05, sdl::EVENT_KEY_DOWN, [scan, 0], (f32::from(mods), 0.0)));
                        pointer.push((at + 0.1, sdl::EVENT_KEY_UP, [scan, 0], (0.0, 0.0)));
                    }
                }
            }
            ("click", &[x, y]) => {
                pointer.push((at, sdl::EVENT_MOUSE_MOTION, [0, 0], (x, y)));
                pointer.push((at + 0.02, sdl::EVENT_MOUSE_BUTTON_DOWN, [0, 0], (x, y)));
                pointer.push((at + 0.06, sdl::EVENT_MOUSE_BUTTON_UP, [0, 0], (x, y)));
            }
            ("f10" | "f11", _) => {
                let key = if what == "f10" { 67 } else { 68 };
                pointer.push((at, sdl::EVENT_KEY_DOWN, [key, 0x4000_0000 | key], (0.0, 0.0)));
                pointer.push((at + 0.05, sdl::EVENT_KEY_UP, [key, 0x4000_0000 | key], (0.0, 0.0)));
            }
            ("close", _) => pointer.push((at, sdl::EVENT_WINDOW_CLOSE_REQUESTED, [0, 0], (0.0, 0.0))),
            ("move", &[x, y]) => pointer.push((at, sdl::EVENT_MOUSE_MOTION, [0, 0], (x, y))),
            ("wheel", &[x, y, dy]) => pointer.push((at, sdl::EVENT_MOUSE_WHEEL, [dy.to_bits(), 0], (x, y))),
            _ => eprintln!("starlight-rt: poke: cannot read {step:?}"),
        }
    }
    out.extend(pointer);
    out
}

fn handle(e: &sdl::Event) {
    if probe_input(e) {
        return;
    }
    if e.kind() == sdl::EVENT_USER {
        WAKE_PENDING.store(false, Release);
        return;
    }
    super::handle_sdl_event(e);
}

// ---- NSTimer --------------------------------------------------------------------------------

struct TimerObj {
    valid: Arc<AtomicBool>,
    interval: f64,
    user_info: Id,
}
fn make_timer(interval: f64, repeats: bool, action: Action, info: Id, schedule: bool) -> Id {
    let obj = create_instance(class_named("NSTimer").unwrap());
    let valid = if schedule {
        add_timer(interval, interval, repeats, action, retain(obj))
    } else {
        Arc::new(AtomicBool::new(true))
    };
    set_state(obj, TimerObj { valid, interval, user_info: retain(info) });
    autorelease(obj)
}
extern "C" fn timer_scheduled(_cls: Id, _: Sel, interval: f64, target: Id, selector: Sel, info: Id, repeats: bool) -> Id {
    make_timer(interval, repeats, Action::Selector { target: retain(target), selector, arg: 0 }, info, true)
}
extern "C" fn timer_scheduled_block(_cls: Id, _: Sel, interval: f64, repeats: bool, block: Id) -> Id {
    make_timer(interval, repeats, Action::Block(crate::objc::foundation::block_copy(block)), 0, true)
}
extern "C" fn timer_with(_cls: Id, _: Sel, interval: f64, target: Id, selector: Sel, info: Id, repeats: bool) -> Id {
    // Not scheduled until added to a run loop; the main loop is the only one, so schedule now.
    make_timer(interval, repeats, Action::Selector { target: retain(target), selector, arg: 0 }, info, true)
}
extern "C" fn timer_invalidate(this: Id, _: Sel) {
    if let Some(t) = state::<TimerObj>(this) {
        t.valid.store(false, Release);
    }
}
extern "C" fn timer_is_valid(this: Id, _: Sel) -> bool {
    state::<TimerObj>(this).is_some_and(|t| t.valid.load(Acquire))
}
extern "C" fn timer_user_info(this: Id, _: Sel) -> Id {
    state::<TimerObj>(this).map_or(0, |t| t.user_info)
}
extern "C" fn timer_interval(this: Id, _: Sel) -> f64 {
    state::<TimerObj>(this).map_or(0.0, |t| t.interval)
}

// ---- performSelector variants on NSObject ---------------------------------------------------

extern "C" fn perform_on_main(this: Id, _: Sel, selector: Sel, arg: Id, wait: bool) {
    let (this, arg) = (retain(this), retain(arg));
    let job = move || {
        msg1(this, selector, arg);
        release(this);
        release(arg);
    };
    if wait { run_on_main_sync(job) } else { run_on_main(job) }
}
extern "C" fn perform_on_main_modes(this: Id, s: Sel, selector: Sel, arg: Id, wait: bool, _modes: Id) {
    perform_on_main(this, s, selector, arg, wait)
}
extern "C" fn perform_after_delay(this: Id, _: Sel, selector: Sel, arg: Id, delay: f64) {
    add_timer(delay, 0.0, false, Action::Selector { target: retain(this), selector, arg: retain(arg) }, 0);
}
extern "C" fn cancel_previous(_cls: Id, _: Sel, target: Id) {
    for tm in TIMERS.lock().unwrap().iter() {
        if matches!(tm.action, Action::Selector { target: t, .. } if t == target) {
            tm.valid.store(false, Release);
        }
    }
}

// ---- CFRunLoop C API ------------------------------------------------------------------------

static MAIN_LOOP: AtomicUsize = AtomicUsize::new(0);
fn main_loop() -> Id {
    let l = MAIN_LOOP.load(Acquire);
    if l != 0 {
        return l;
    }
    let obj = create_instance(class_named("NSObject").unwrap());
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    MAIN_LOOP.store(obj, Release);
    obj
}
extern "C" fn cf_get_main() -> Id {
    main_loop()
}
/// Only the main thread runs a loop of ours; background CFRunLoops are the main one too.
// ponytail: one shared run loop; give threads their own if a guest thread runs CFRunLoopRun.
extern "C" fn cf_get_current() -> Id {
    main_loop()
}
pub extern "C" fn cf_source_create(_alloc: usize, _order: isize, context: *const usize) -> Id {
    let obj = create_instance(class_named("NSObject").unwrap());
    let (info, perform) = unsafe { (*context.add(1), *context.add(9)) };
    set_state(obj, Source { info, perform, signaled: AtomicBool::new(false) });
    obj
}
extern "C" fn cf_add_source(_rl: Id, source: Id, mode: Id) {
    note_mode(mode);
    let mut s = SOURCES.lock().unwrap();
    if !s.contains(&source) {
        s.push(retain(source));
    }
}
pub extern "C" fn cf_source_signal(source: Id) {
    if let Some(s) = state::<Source>(source) {
        s.signaled.store(true, Release);
    }
}
extern "C" fn cf_wake_up(_rl: Id) {
    wake_main();
}
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn cf_stop(_rl: Id) {
    STOP.store(true, Release);
    wake_main();
}
/// Modes of a program's own that something was added to. The usual ones (default, common, AppKit's) are one and the same here.
// ponytail: whoever runs one of these gets the whole main loop; give each its own list if a program minds.
static OWN_MODES: Mutex<Vec<String>> = Mutex::new(Vec::new());
fn own_mode(mode: Id) -> Option<String> {
    let name = if mode == 0 { String::new() } else { crate::objc::foundation::string(mode) };
    (!name.is_empty() && !name.starts_with("kCFRunLoop") && !name.starts_with("NS")).then_some(name)
}
fn note_mode(mode: Id) {
    if let Some(name) = own_mode(mode) {
        let mut all = OWN_MODES.lock().unwrap();
        if !all.contains(&name) {
            all.push(name);
        }
    }
}
/// kCFRunLoopRunFinished 1, Stopped 2, TimedOut 3, HandledSource 4.
extern "C" fn cf_run_in_mode(mode: Id, seconds: f64, _return_after_source: bool) -> i32 {
    // Roblox's SDL looks for gamepads in a mode "SDLJoystick", in the middle of a frame. Nothing is in that mode, so nothing
    // may run: Studio tore down the place that it was drawing, and stopped itself.
    if own_mode(mode).is_some_and(|name| !OWN_MODES.lock().unwrap().contains(&name)) {
        return 1;
    }
    if !is_main_thread() {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds.clamp(0.0, 1.0)));
        return 3;
    }
    let end = now() + seconds;
    loop {
        run_main_once((end - now()).max(0.0));
        if STOP.swap(false, AcqRel) {
            return 2;
        }
        if now() >= end {
            return 3;
        }
    }
}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    // NSRunLoop: a shared main run loop object (display links and timers are added to it; we run one loop).
    static MAIN_RUN_LOOP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    extern "C" fn run_loop_main(_: Id, _: Sel) -> Id {
        *MAIN_RUN_LOOP.get_or_init(|| create_instance(class_named("NSRunLoop").unwrap()))
    }
    if class_named("NSRunLoop").is_none() {
        define_class("NSRunLoop", class_named("NSObject"), 8, &[], &[
            ("mainRunLoop", run_loop_main as *const () as usize),
            ("currentRunLoop", run_loop_main as *const () as usize),
        ]);
    }
    define_class(
        "NSTimer",
        class_named("NSObject"),
        8,
        m! { "invalidate" => timer_invalidate, "isValid" => timer_is_valid, "userInfo" => timer_user_info,
             "timeInterval" => timer_interval },
        m! { "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:" => timer_scheduled,
             "scheduledTimerWithTimeInterval:repeats:block:" => timer_scheduled_block,
             "timerWithTimeInterval:target:selector:userInfo:repeats:" => timer_with },
    );
    let object = class_named("NSObject").unwrap();
    add_methods(object, [
        (sel("performSelectorOnMainThread:withObject:waitUntilDone:"), perform_on_main as *const () as usize),
        (sel("performSelectorOnMainThread:withObject:waitUntilDone:modes:"), perform_on_main_modes as *const () as usize),
        (sel("performSelector:withObject:afterDelay:"), perform_after_delay as *const () as usize),
    ]);
    add_methods(unsafe { (*object).isa }, [(sel("cancelPreviousPerformRequestsWithTarget:"), cancel_previous as *const () as usize)]);
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_CFRunLoopGetMain" => cf_get_main, "_CFRunLoopGetCurrent" => cf_get_current,
        "_CFRunLoopSourceCreate" => cf_source_create, "_CFRunLoopAddSource" => cf_add_source,
        "_CFRunLoopSourceSignal" => cf_source_signal, "_CFRunLoopWakeUp" => cf_wake_up,
        "_CFRunLoopStop" => cf_stop, "_CFRunLoopRunInMode" => cf_run_in_mode,
        "_CFRunLoopAddCommonMode" => cf_ignore, "_CFRunLoopRemoveSource" => cf_remove_source, "_CFRunLoopSourceInvalidate" => cf_source_invalidate,
        "_CFRunLoopIsWaiting" => cf_is_waiting, "_CFRunLoopObserverCreate" => cf_observer_create, "_CFRunLoopAddObserver" => cf_add_observer,
        "_CFRunLoopRemoveObserver" => cf_remove_observer, "_CFRunLoopObserverInvalidate" => cf_observer_invalidate,
        "_CFRunLoopTimerCreate" => cf_timer_create, "_CFRunLoopAddTimer" => cf_add_timer, "_CFRunLoopTimerSetNextFireDate" => cf_timer_set_next,
        "_CFRunLoopTimerInvalidate" => cf_timer_invalidate, "_CFRunLoopTimerGetInterval" => cf_timer_interval,
    }
}

#[test]
fn a_mode_without_sources_runs_nothing() {
    crate::objc::symbols();
    let mode = crate::objc::foundation::nsstring("SDLJoystick");
    assert_eq!(cf_run_in_mode(mode, 5.0, true), 1);
    note_mode(crate::objc::foundation::nsstring("kCFRunLoopDefaultMode"));
    assert!(OWN_MODES.lock().unwrap().is_empty());
    note_mode(mode);
    assert_eq!(cf_run_in_mode(mode, 0.0, true), 3);
}

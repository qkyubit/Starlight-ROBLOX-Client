//! AppKit for a desktop program (Roblox Studio, whose Qt runs the event loop itself): many windows and popups with places on the
//! screen, an event queue, modal sessions, and views drawn by the processor into IOSurfaces. `define` replaces the player's
//! methods with these, and only when such a program is loaded.
//!
//! Places: Wayland tells nobody where a window is, so a window is where the program last put it. Popups go to the desktop as an
//! offset from their parent, and pointer positions come in relative to a window: both stay right wherever the window really is.

use super::*;
use crate::objc::collections::{date_of, num};
use crate::objc::reflect::{get, set, set_object};
use std::collections::VecDeque;
use std::sync::Arc;

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}
macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}
/// objc_msgSend as this type.
macro_rules! send {
    ($ty:ty) => {
        std::mem::transmute::<*const (), $ty>(msgsend::objc_msgSend as *const ())
    };
}

// ---- the event queue ------------------------------------------------------------------------

static EVENTS: Mutex<VecDeque<Id>> = Mutex::new(VecDeque::new());
/// An event came in since the queue was last searched: the run loop must not sleep on it.
static POSTED: AtomicBool = AtomicBool::new(false);

/// Queues an event. A pointer that only moves on replaces its last place, as on macOS, so a slow program does not fall behind.
pub fn post(event: Id) {
    let mut queue = EVENTS.lock().unwrap();
    let old = queue.back().and_then(|&b| event_state(b));
    if let (Some(old), Some(new)) = (old, event_state(event))
        && matches!(new.kind, 5 | 6 | 7 | 27)
        && (old.kind, old.window, old.modifiers) == (new.kind, new.window, new.modifiers)
    {
        new.delta = Point { x: new.delta.x + old.delta.x, y: new.delta.y + old.delta.y };
        *old = new.clone();
    } else {
        queue.push_back(retain(event));
    }
    drop(queue);
    POSTED.store(true, Release);
    if !runloop::is_main_thread() {
        runloop::wake_main();
    }
}
/// The first event the mask wants; it stays in the queue unless `take`.
fn queued(mask: u64, take: bool) -> Id {
    let mut queue = EVENTS.lock().unwrap();
    let wanted = |e: &Id| event_state(*e).is_some_and(|e| mask & 1u64.checked_shl(e.kind as u32).unwrap_or(0) != 0);
    match queue.iter().position(wanted) {
        Some(i) if take => autorelease(queue.remove(i).unwrap()),
        Some(i) => queue[i],
        None => 0,
    }
}
/// -nextEventMatchingMask:…: runs the loop (timers, sources, drawing) until there is an event or `deadline` has passed.
pub fn next_event(mask: u64, deadline: f64, take: bool) -> Id {
    runloop::run_observers(runloop::ENTRY);
    loop {
        POSTED.store(false, Release);
        let mut event = queued(mask, take);
        if event == 0 {
            runloop::run_main_once((deadline - runloop::now()).clamp(0.0, 10.0));
            event = queued(mask, take);
        }
        if event != 0 && take {
            let old = std::mem::replace(&mut app().current_event, retain(event));
            release(old);
        }
        if event != 0 || runloop::now() >= deadline {
            return event;
        }
    }
}
extern "C" fn app_next_event(_this: Id, _: Sel, mask: u64, until: Id, mode: Id, take: bool) -> Id {
    if mode != 0 && string(mode).contains("Momentum") {
        return queued(mask, take); // Qt only wants a look at the queue
    }
    let left = if until == 0 { 0.0 } else { date_of(until) - std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() };
    next_event(mask, runloop::now() + left.max(0.0), take)
}
extern "C" fn app_post_event(_this: Id, _: Sel, event: Id, at_start: bool) {
    if at_start {
        EVENTS.lock().unwrap().push_front(retain(event));
        POSTED.store(true, Release);
        runloop::wake_main();
    } else {
        post(event);
        runloop::wake_main();
    }
}
/// +otherEventWithType:…: a program's note to itself (Qt wakes its loop with one).
#[allow(clippy::too_many_arguments)]
extern "C" fn ev_other(_cls: Id, _: Sel, kind: usize, at: Point, modifiers: usize, timestamp: f64, _window: isize, _context: Id, subtype: i16, data1: isize, data2: isize) -> Id {
    let e = make_event(Event {
        kind, window: 0, location: at, modifiers, key_code: 0, chars: String::new(), chars_plain: String::new(), repeat: false,
        delta: Point::default(), button: 0, clicks: 0, timestamp, precise: false, tracking: 0,
    });
    set(e, sel("subtype"), subtype as usize);
    set(e, sel("data1"), data1 as usize);
    set(e, sel("data2"), data2 as usize);
    e
}

/// +enterExitEventWithType:…: Qt makes one to tell itself that a window came up under the pointer.
#[allow(clippy::too_many_arguments)]
extern "C" fn ev_enter_exit(_cls: Id, _: Sel, kind: usize, at: Point, modifiers: usize, timestamp: f64, window: isize, _context: Id, _number: isize, tracking: isize, _data: usize) -> Id {
    make_event(Event {
        kind, window: app_window_numbered(0, 0, window), location: at, modifiers, key_code: 0, chars: String::new(), chars_plain: String::new(), repeat: false,
        delta: Point::default(), button: 0, clicks: 0, timestamp, precise: false, tracking: tracking as Id,
    })
}

// ---- running, stopping, modal sessions --------------------------------------------------------

/// Runs may be nested; `stop:` ends the innermost.
static DEPTH: AtomicUsize = AtomicUsize::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn app_run(this: Id, _: Sel) {
    msg0(this, sel("finishLaunching"));
    DEPTH.fetch_add(1, AcqRel);
    while !STOP.swap(false, AcqRel) {
        let pool = pool_push();
        let event = next_event(u64::MAX, f64::INFINITY, true);
        if event != 0 {
            msg1(this, sel("sendEvent:"), event);
        }
        pool_pop(pool);
    }
    DEPTH.fetch_sub(1, AcqRel);
}
extern "C" fn app_stop(_this: Id, _: Sel, _sender: Id) {
    match modal().last_mut() {
        Some(m) if m.running => m.answer = Some(STOPPED),
        _ => STOP.store(true, Release),
    }
    runloop::wake_main();
}
extern "C" fn app_is_running(_this: Id, _: Sel) -> bool {
    DEPTH.load(Acquire) > 0
}

const STOPPED: isize = -1000;
const ABORTED: isize = -1001;
const CONTINUES: isize = -1002;

struct Modal {
    session: usize,
    window: Id,
    /// Inside runModalForWindow:, whose loop is ours.
    running: bool,
    answer: Option<isize>,
}
/// Main thread only, like everything of NSApplication's.
fn modal() -> &'static mut Vec<Modal> {
    static mut SESSIONS: Vec<Modal> = Vec::new();
    #[allow(static_mut_refs)]
    unsafe {
        &mut SESSIONS
    }
}
extern "C" fn modal_begin(_this: Id, _: Sel, window: Id) -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let session = NEXT.fetch_add(1, Relaxed);
    modal().push(Modal { session, window: retain(window), running: false, answer: None });
    show(window);
    unsafe { sdl::SDL_SetWindowModal(w(window).sdl, true) };
    become_key(window);
    session
}
extern "C" fn modal_run(this: Id, _: Sel, session: usize) -> isize {
    loop {
        if let Some(answer) = modal().iter().find(|m| m.session == session).map_or(Some(STOPPED), |m| m.answer) {
            return answer;
        }
        let event = next_event(u64::MAX, 0.0, true);
        if event == 0 {
            return CONTINUES;
        }
        msg1(this, sel("sendEvent:"), event);
    }
}
extern "C" fn modal_end(_this: Id, _: Sel, session: usize) {
    if let Some(i) = modal().iter().position(|m| m.session == session) {
        let m = modal().remove(i);
        if let Some(st) = window_state(m.window).filter(|st| !st.sdl.is_null()) {
            unsafe { sdl::SDL_SetWindowModal(st.sdl, false) };
        }
        release(m.window);
    }
}
/// Everything else waits while `going`; `owner` is what the program hears as its modal window. Ends early when the program
/// stops the modal session (its answer is the result).
pub fn modal_while(owner: Id, mut going: impl FnMut() -> bool) -> isize {
    modal().push(Modal { session: 0, window: retain(owner), running: true, answer: None });
    let depth = modal().len();
    let app = NSAPP.load(Acquire);
    let answer = loop {
        if let Some(answer) = modal().get(depth - 1).map_or(Some(ABORTED), |m| m.answer) {
            break answer;
        }
        if !going() {
            break CONTINUES;
        }
        let pool = pool_push();
        let event = next_event(u64::MAX, runloop::now() + 0.25, true);
        if event != 0 && app != 0 {
            msg1(app, sel("sendEvent:"), event);
        }
        pool_pop(pool);
    };
    modal().truncate(depth - 1);
    release(owner);
    answer
}
/// Draws a window of ours that belongs to no NSWindow (a menu, a dialog): `wide` points across.
pub fn paint_popup(window: *mut sdl::Window, wide: f64, text: f64, how: impl FnOnce(&crate::overlay::Brush)) {
    unsafe {
        let screen = sdl::SDL_GetWindowSurface(window);
        if screen.is_null() {
            return;
        }
        let (w, h) = surface_size(screen);
        if let Some((mut pixels, _)) = crate::overlay::draw(w as u32, h as u32, f64::from(w) / wide, text, how) {
            let source = sdl::SDL_CreateSurfaceFrom(w, h, sdl::PIXELFORMAT_ARGB8888, pixels.as_mut_ptr().cast(), w * 4);
            sdl::SDL_SetSurfaceBlendMode(source, 0);
            let all = sdl::Rect { x: 0, y: 0, w, h };
            sdl::SDL_BlitSurface(source, &all, screen, &all);
            sdl::SDL_DestroySurface(source);
            sdl::SDL_UpdateWindowSurfaceRects(window, &all, 1);
        }
    }
}
extern "C" fn modal_for_window(this: Id, cmd: Sel, window: Id) -> isize {
    if window == 0 {
        return ABORTED;
    }
    if let Some(answer) = panels::run_modal(window) {
        return answer;
    }
    let session = modal_begin(this, cmd, window);
    modal().last_mut().unwrap().running = true;
    let answer = loop {
        if let Some(answer) = modal().iter().find(|m| m.session == session).map_or(Some(STOPPED), |m| m.answer) {
            break answer;
        }
        let pool = pool_push();
        let event = next_event(u64::MAX, runloop::now() + 0.25, true);
        if event != 0 {
            msg1(this, sel("sendEvent:"), event);
        }
        pool_pop(pool);
    };
    modal_end(this, cmd, session);
    answer
}
extern "C" fn modal_stop(_this: Id, cmd: Sel, code: isize) {
    if let Some(m) = modal().last_mut() {
        m.answer = Some(match sel_name(cmd).as_ref() { "stopModalWithCode:" => code, "abortModal" => ABORTED, _ => STOPPED });
        runloop::wake_main();
    }
}
extern "C" fn modal_window(_this: Id, _: Sel) -> Id {
    modal().last().map_or(0, |m| m.window)
}

pub fn modal_open() -> bool {
    !modal().is_empty()
}
/// While a dialog is modal, clicks and keys elsewhere do nothing.
pub fn blocked(window: Id) -> bool {
    modal().last().is_some_and(|m| m.window != window) && popup_kind(window).is_none()
}
/// Runs the local monitors, then hands the event to its window.
extern "C" fn app_send_event(_this: Id, _: Sel, event: Id) {
    let Some(event) = monitored(event).filter(|&e| event_state(e).is_some_and(|e| e.window != 0)) else { return };
    let e = ev(event);
    if !(blocked(e.window) && matches!(e.kind, 1 | 3 | 5 | 6 | 7 | 10 | 11 | 22 | 25 | 27)) && window_state(e.window).is_some() && !(e.kind == 10 && menubar::key_equivalent(event)) {
        msg1(e.window, sel("sendEvent:"), event);
    }
}
extern "C" fn app_ordered_windows(_this: Id, _: Sel) -> Id {
    let mut windows = STACK.lock().unwrap().clone();
    windows.reverse();
    autorelease(array(windows))
}
extern "C" fn app_window_numbered(_this: Id, _: Sel, n: isize) -> Id {
    app().windows.iter().copied().find(|&x| w(x).sdl_id as isize == n && n != 0).unwrap_or(0)
}

// ---- windows --------------------------------------------------------------------------------

/// The windows on the screen, the one shown last at the end.
static STACK: Mutex<Vec<Id>> = Mutex::new(Vec::new());
/// (window, the window it belongs to): the desktop destroys and hides them together.
static PARENTS: Mutex<Vec<(Id, Id)>> = Mutex::new(Vec::new());
pub static MOUSE_WINDOW: AtomicUsize = AtomicUsize::new(0);

const TITLED: usize = 1;
const RESIZABLE: usize = 8;

/// Pixels per point: a whole number, as on a Mac. A desktop at 150% gets twice the pixels, scaled down as they are shown.
pub fn scale() -> f64 {
    let mode = unsafe { sdl::SDL_GetCurrentDisplayMode(sdl::SDL_GetPrimaryDisplay()) };
    let density = if mode.is_null() { 1.0 } else { f64::from(unsafe { *(mode.add(16) as *const f32) }) };
    (density.max(1.0) * point_scale() - 0.1).ceil().max(1.0)
}
extern "C" fn backing_scale(_this: Id, _: Sel) -> f64 {
    scale()
}

#[allow(clippy::too_many_arguments)]
extern "C" fn win_init_screen(this: Id, cmd: Sel, content: Rect, style: usize, backing: usize, defer: bool, _screen: Id) -> Id {
    win_init(this, cmd, content, style, backing, defer)
}
/// The desktop's window is only made when it is first shown: whether it is a popup, and whose, is known then.
extern "C" fn win_init(this: Id, _: Sel, content: Rect, style: usize, _backing: usize, _defer: bool) -> Id {
    set_state(this, Window {
        frame: content,
        sdl: std::ptr::null_mut(),
        sdl_id: 0,
        title: String::new(),
        style,
        content: 0,
        delegate: 0,
        first_responder: this,
        min_size: Size::default(),
        visible: false,
        mouse_moved: false,
        fullscreen: false,
        mouse_down_view: 0,
        glass: false,
        cut: None,
        id: this,
    });
    set(this, sel("opaque"), 1);
    let init = unsafe { send!(extern "C" fn(Id, Sel, Rect) -> Id) };
    let view = init(msg0(class_named("NSView").unwrap() as Id, sel("alloc")), sel("initWithFrame:"), Rect { origin: Point::default(), size: content.size });
    msg1(this, sel("setContentView:"), view);
    release(view);
    app().windows.push(this);
    w(this).frame.size.h += title_bar(this);
    this
}
/// The menu bar came or went: the window stays as large, its content does not.
pub fn strip_changed(this: Id) {
    if w(this).content != 0 {
        unsafe { send!(extern "C" fn(Id, Sel, Size))(w(this).content, sel("setFrameSize:"), content_size(this)) };
        window_notify(this, "NSWindowDidResizeNotification", "windowDidResize:");
    }
}
/// Handles what comes in for so many seconds at most, without giving the program its events.
pub fn wait(seconds: f64) {
    next_event(0, runloop::now() + seconds, false);
}
/// SDL's number of the window shown last (scripted input goes there).
pub fn front() -> u32 {
    STACK.lock().unwrap().last().map_or(0, |&x| w(x).sdl_id)
}
const MENU: isize = 101;
/// SDL's kind of popup for a borderless window at a menu's or a tooltip's level, or a borderless panel floating above the
/// others (Studio's tour): Wayland lets a program place only popups, and puts any other window where it likes. SDL's
/// tooltips let the mouse through.
fn popup_kind(window: Id) -> Option<u64> {
    const FLOATING: isize = 3;
    const TOOLTIP: isize = 1000;
    let level = get(window, sel("level")) as isize;
    if w(window).style & TITLED != 0 || level < FLOATING || level < MENU && !is_panel(window) {
        return None;
    }
    Some(if level >= TOOLTIP || get(window, sel("ignoresMouseEvents")) & 0xFF != 0 { sdl::WINDOW_TOOLTIP } else { sdl::WINDOW_POPUP_MENU })
}
/// Whether the desktop's window is such a popup. (Level and style may have changed since it was made.)
fn popped(window: Id) -> bool {
    !w(window).sdl.is_null() && unsafe { sdl::SDL_GetWindowFlags(w(window).sdl) } & (sdl::WINDOW_TOOLTIP | sdl::WINDOW_POPUP_MENU) != 0
}
/// The window a new popup or dialog belongs to: menus to the window with the keyboard, tooltips to the one under the pointer,
/// floating panels to the main window shown last.
fn parent_for(window: Id, popup: Option<u64>) -> Id {
    let shown = STACK.lock().unwrap().clone();
    let usable = |id: Id| id != 0 && id != window && shown.contains(&id);
    let (key, mouse) = (app().key_window, MOUSE_WINDOW.load(Acquire));
    let wanted = match popup {
        Some(_) if (get(window, sel("level")) as isize) < MENU => [shown.iter().rev().copied().find(|&id| usable(id) && !is_panel(id)).unwrap_or(0), 0],
        Some(sdl::WINDOW_TOOLTIP) => [mouse, key],
        Some(_) => [key, mouse],
        None => [modal().iter().rev().map(|m| m.window).find(|&m| usable(m)).unwrap_or(0), 0],
    };
    wanted.into_iter().find(|&id| usable(id)).or_else(|| shown.iter().copied().find(|&id| usable(id) && popup_kind(id).is_none())).unwrap_or(0)
}
/// Where a window's top left corner is, seen from its parent's, in SDL's units.
fn offset(window: Id, parent: Id) -> (i32, i32) {
    let (a, b) = (w(window).frame, w(parent).frame);
    let k = point_scale();
    let down = (b.origin.y + b.size.h) - (a.origin.y + a.size.h);
    (((a.origin.x - b.origin.x) * k).round() as i32, (down * k).round() as i32)
}
fn make_sdl_window(this: Id) {
    let st = w(this);
    let k = point_scale();
    let (wide, high) = ((st.frame.size.w * k).round().max(1.0) as i32, (st.frame.size.h * k).round().max(1.0) as i32);
    let popup = popup_kind(this);
    // On Wayland a 3D view lies below its window and is seen through it (`metal::child`).
    // A floating panel may be cut to a shape (`shape`), which takes transparency too.
    let floating = popup.is_some() && (get(this, sel("level")) as isize) < MENU;
    st.glass = (floating || crate::metal::enabled() && crate::metal::child::wayland()) && get(this, sel("opaque")) & 0xFF != 0;
    let see_through = st.glass || get(this, sel("opaque")) & 0xFF == 0;
    let look = sdl::WINDOW_HIDDEN | sdl::WINDOW_HIGH_PIXEL_DENSITY | if see_through { sdl::WINDOW_TRANSPARENT } else { 0 };
    // A panel or a dialog stays above the window it belongs to; a further main window is on its own.
    let belongs = popup.is_some() || modal().last().is_some_and(|m| m.window == this) || is_panel(this);
    let parent = if belongs { parent_for(this, popup) } else { 0 };
    unsafe {
        st.sdl = match popup.filter(|_| parent != 0) {
            Some(kind) => {
                let (x, y) = offset(this, parent);
                let quiet = if floating { sdl::WINDOW_NOT_FOCUSABLE } else { 0 }; // it takes no keys by itself
                sdl::SDL_CreatePopupWindow(w(parent).sdl, x, y, wide, high, look | kind | quiet)
            }
            None => {
                let frame = if st.style & TITLED == 0 { sdl::WINDOW_BORDERLESS } else { 0 } | if st.style & RESIZABLE != 0 { sdl::WINDOW_RESIZABLE } else { 0 };
                let title = shown_title(&st.title);
                let win = sdl::SDL_CreateWindow(title.as_ptr(), wide, high, look | frame);
                if !win.is_null() {
                    set_icon(win);
                    if parent != 0 {
                        sdl::SDL_SetWindowParent(win, w(parent).sdl);
                    }
                    if st.min_size.w > 0.0 {
                        sdl::SDL_SetWindowMinimumSize(win, (st.min_size.w * k) as i32, (st.min_size.h * k) as i32);
                    }
                }
                win
            }
        };
        if st.sdl.is_null() {
            eprintln!("starlight-rt: window: {}", sdl::error());
            return;
        }
        st.sdl_id = sdl::SDL_GetWindowID(st.sdl);
        let alpha = get(this, sel("alphaBits"));
        if alpha != 0 {
            sdl::SDL_SetWindowOpacity(st.sdl, f64::from_bits(alpha as u64) as f32);
        }
    }
    WINDOWS_BY_SDL.lock().unwrap().push((st.sdl_id, this));
    st.cut = None;
    shape(this);
    if parent != 0 {
        PARENTS.lock().unwrap().push((this, parent));
    }
}
pub fn is_panel(window: Id) -> bool {
    let panel = class_named("NSPanel").unwrap();
    let mut c = isa(window);
    while !c.is_null() && c != panel {
        c = unsafe { (*c).superclass };
    }
    !c.is_null()
}
/// Gives the desktop's window back. SDL would take a window's popups and dialogs along with it, so those are let go first.
fn drop_sdl_window(this: Id, st: &mut Window) {
    let children: Vec<Id> = PARENTS.lock().unwrap().iter().filter(|p| p.1 == this).map(|p| p.0).collect();
    for child in children {
        if popped(child) {
            drop_sdl_window(child, w(child));
        } else {
            unsafe { sdl::SDL_SetWindowParent(w(child).sdl, std::ptr::null_mut()) };
        }
    }
    PARENTS.lock().unwrap().retain(|p| p.0 != this && p.1 != this);
    if !st.sdl.is_null() {
        WINDOWS_BY_SDL.lock().unwrap().retain(|x| x.1 != this);
        crate::metal::window_going(st.sdl_id);
        unsafe { sdl::SDL_DestroyWindow(st.sdl) };
        st.sdl = std::ptr::null_mut();
        st.sdl_id = 0;
    }
}
/// The NSWindow itself goes away; its state is not to be reached through `w` any more.
pub fn window_gone(st: &mut Window) {
    let this = st.id;
    drop_sdl_window(this, st);
    STACK.lock().unwrap().retain(|&x| x != this);
    DIRTY.lock().unwrap().retain(|x| x.0 != this);
    let _ = MOUSE_WINDOW.compare_exchange(this, 0, AcqRel, Relaxed);
    if let Some(a) = state::<App>(NSAPP.load(Acquire)) {
        a.windows.retain(|&x| x != this);
        if a.key_window == this {
            a.key_window = 0;
        }
    }
    for &e in EVENTS.lock().unwrap().iter() {
        if let Some(e) = event_state(e).filter(|e| e.window == this) {
            e.window = 0;
        }
    }
    let content = std::mem::take(&mut st.content);
    if content != 0 {
        set_view_window(content, 0);
        release(content);
    }
}

fn show(this: Id) {
    let new = w(this).sdl.is_null(); // a popup loses its window with the one it belongs to
    if new {
        make_sdl_window(this);
    }
    let st = w(this);
    if st.sdl.is_null() {
        return;
    }
    if st.visible && !new {
        unsafe { sdl::SDL_RaiseWindow(st.sdl) };
    } else {
        st.visible = true;
        unsafe {
            sdl::SDL_ShowWindow(st.sdl);
            sdl::SDL_StartTextInput(st.sdl);
        }
        crate::overlay::first_picture();
        window_notify(this, "NSWindowDidOrderOnScreenAndFinishAnimatingNotification", "-");
        window_notify(this, "NSWindowDidChangeOcclusionStateNotification", "windowDidChangeOcclusionState:");
        display_tree(st.content);
    }
    let mut stack = STACK.lock().unwrap();
    stack.retain(|&x| x != this);
    stack.push(this);
    drop(stack);
    adopt_panels();
}
/// A panel stays above the main window, whichever of the two is shown first: a plugin's window comes while its place is still opening.
fn adopt_panels() {
    let shown = STACK.lock().unwrap().clone();
    let Some(&main) = shown.iter().rev().find(|&&id| !is_panel(id) && popup_kind(id).is_none()) else { return };
    let mut parents = PARENTS.lock().unwrap();
    for &panel in shown.iter().filter(|&&id| is_panel(id) && !popped(id)) {
        if !parents.iter().any(|p| p.0 == panel) {
            unsafe { sdl::SDL_SetWindowParent(w(panel).sdl, w(main).sdl) };
            parents.push((panel, main));
        }
    }
}
extern "C" fn win_order_front(this: Id, _: Sel, _sender: Id) {
    show(this);
}
extern "C" fn win_make_key_and_order_front(this: Id, _: Sel, _sender: Id) {
    show(this);
    become_key(this);
}
extern "C" fn win_order_out(this: Id, _: Sel, _sender: Id) {
    let st = w(this);
    if !st.visible {
        return;
    }
    st.visible = false;
    STACK.lock().unwrap().retain(|&x| x != this);
    if popped(this) {
        drop_sdl_window(this, w(this)); // it may belong to another window next time
    } else {
        unsafe { sdl::SDL_HideWindow(st.sdl) };
    }
    if app().key_window == this {
        app().key_window = 0;
        window_notify(this, "NSWindowDidResignKeyNotification", "windowDidResignKey:");
    }
    window_notify(this, "NSWindowDidOrderOffScreenNotification", "-");
    window_notify(this, "NSWindowDidChangeOcclusionStateNotification", "windowDidChangeOcclusionState:");
}
extern "C" fn win_order_window(this: Id, cmd: Sel, place: isize, _other: isize) {
    if place == 0 { win_order_out(this, cmd, 0) } else { show(this) }
}
extern "C" fn win_occlusion(this: Id, _: Sel) -> usize {
    if w(this).visible { 2 } else { 0 }
}
extern "C" fn win_set_frame(this: Id, _: Sel, f: Rect, _display: bool) {
    let st = w(this);
    let old = st.frame;
    let k = point_scale();
    if !st.sdl.is_null() && old.size != f.size {
        unsafe { sdl::SDL_SetWindowSize(st.sdl, (f.size.w * k).round().max(1.0) as i32, (f.size.h * k).round().max(1.0) as i32) };
    }
    put(this, f);
    let parent = PARENTS.lock().unwrap().iter().find(|p| p.0 == this).map(|p| p.1);
    if let Some(parent) = parent.filter(|_| popped(this) && old != f) {
        let (x, y) = offset(this, parent);
        unsafe { sdl::SDL_SetWindowPosition(st.sdl, x, y) };
    }
}
/// The window's new frame, told to its views and to everyone who listens.
fn put(this: Id, f: Rect) {
    let old = w(this).frame;
    let content = w(this).content;
    resized(this, f);
    if old.size != f.size {
        display_tree(content);
    }
    if old.origin != f.origin {
        window_notify(this, "NSWindowDidMoveNotification", "windowDidMove:");
    }
}
extern "C" fn win_set_frame_animate(this: Id, cmd: Sel, f: Rect, display: bool, _animate: bool) {
    win_set_frame(this, cmd, f, display)
}
extern "C" fn win_set_frame_origin(this: Id, cmd: Sel, p: Point) {
    win_set_frame(this, cmd, Rect { origin: p, size: w(this).frame.size }, true)
}
extern "C" fn win_set_frame_top_left(this: Id, cmd: Sel, p: Point) {
    win_set_frame_origin(this, cmd, Point { x: p.x, y: p.y - w(this).frame.size.h })
}
/// A new size keeps the top left corner, as on macOS.
extern "C" fn win_set_content_size(this: Id, cmd: Sel, size: Size) {
    win_set_frame(this, cmd, grown(w(this).frame, Size { h: size.h + title_bar(this), ..size }), true)
}
fn grown(f: Rect, size: Size) -> Rect {
    Rect { origin: Point { x: f.origin.x, y: f.origin.y + f.size.h - size.h }, size }
}
extern "C" fn win_set_min_size(this: Id, _: Sel, size: Size) {
    w(this).min_size = size;
    let k = point_scale();
    if !w(this).sdl.is_null() {
        unsafe { sdl::SDL_SetWindowMinimumSize(w(this).sdl, (size.w * k) as i32, (size.h * k) as i32) };
    }
}
extern "C" fn win_set_title(this: Id, _: Sel, title: Id) {
    let t = string(title);
    if !w(this).sdl.is_null() {
        unsafe { sdl::SDL_SetWindowTitle(w(this).sdl, shown_title(&t).as_ptr()) };
    }
    w(this).title = t;
}
extern "C" fn win_set_style(this: Id, _: Sel, style: usize) {
    let st = w(this);
    st.style = style;
    if !st.sdl.is_null() && !popped(this) {
        unsafe {
            sdl::SDL_SetWindowBordered(st.sdl, style & TITLED != 0);
            sdl::SDL_SetWindowResizable(st.sdl, style & RESIZABLE != 0);
        }
    }
}
/// Only says that a display pass is due (Qt, after each flush), and the run loop makes one before it sleeps anyway.
extern "C" fn win_views_need_display(_this: Id, _: Sel, _yes: bool) {}
/// A document window's title is its file's name.
extern "C" fn win_set_title_file(this: Id, cmd: Sel, path: Id) {
    let path = string(path);
    win_set_title(this, cmd, s(path.rsplit('/').next().unwrap_or("")));
}
extern "C" fn win_alpha(this: Id, _: Sel) -> f64 {
    let bits = get(this, sel("alphaBits"));
    if bits == 0 { 1.0 } else { f64::from_bits(bits as u64) }
}
extern "C" fn win_set_alpha(this: Id, _: Sel, alpha: f64) {
    set(this, sel("alphaBits"), alpha.max(0.001).to_bits() as usize);
    if !w(this).sdl.is_null() {
        unsafe { sdl::SDL_SetWindowOpacity(w(this).sdl, alpha as f32) };
        shape(this);
    }
}
extern "C" fn win_flag(this: Id, cmd: Sel) -> bool {
    let wanted = if sel_name(cmd) == "isZoomed" { sdl::WINDOW_MAXIMIZED } else { sdl::WINDOW_MINIMIZED };
    !w(this).sdl.is_null() && unsafe { sdl::SDL_GetWindowFlags(w(this).sdl) } & wanted != 0
}
extern "C" fn win_zoom(this: Id, _: Sel, _sender: Id) {
    if w(this).sdl.is_null() {
        make_sdl_window(this);
    }
    let win = w(this).sdl;
    unsafe { if win_flag(this, sel("isZoomed")) { sdl::SDL_RestoreWindow(win) } else { sdl::SDL_MaximizeWindow(win) } };
}
extern "C" fn win_miniaturize(this: Id, _: Sel, _sender: Id) {
    unsafe { sdl::SDL_MinimizeWindow(w(this).sdl) };
}
extern "C" fn win_deminiaturize(this: Id, _: Sel, _sender: Id) {
    unsafe { sdl::SDL_RestoreWindow(w(this).sdl) };
}
extern "C" fn win_close(this: Id, cmd: Sel) {
    win_order_out(this, cmd, 0);
    window_notify(this, "NSWindowWillCloseNotification", "windowWillClose:");
}
extern "C" fn win_to_screen(this: Id, _: Sel, r: Rect) -> Rect {
    let o = w(this).frame.origin;
    Rect::new(r.origin.x + o.x, r.origin.y + o.y, r.size.w, r.size.h)
}
extern "C" fn win_from_screen(this: Id, _: Sel, r: Rect) -> Rect {
    let o = w(this).frame.origin;
    Rect::new(r.origin.x - o.x, r.origin.y - o.y, r.size.w, r.size.h)
}
extern "C" fn win_point_to_screen(this: Id, _: Sel, p: Point) -> Point {
    let o = w(this).frame.origin;
    Point { x: p.x + o.x, y: p.y + o.y }
}
pub extern "C" fn win_point_from_screen(this: Id, _: Sel, p: Point) -> Point {
    let o = w(this).frame.origin;
    Point { x: p.x - o.x, y: p.y - o.y }
}
pub extern "C" fn mouse_location(_cls: Id, _: Sel) -> Point {
    let window = MOUSE_WINDOW.load(Acquire);
    let p = *MOUSE.lock().unwrap();
    if window == 0 { p } else { win_point_to_screen(window, 0, p) }
}
extern "C" fn win_mouse_location(this: Id, _: Sel) -> Point {
    win_point_from_screen(this, 0, mouse_location(0, 0))
}
extern "C" fn win_number_at(_cls: Id, _: Sel, p: Point, below: isize) -> isize {
    let mut stack = STACK.lock().unwrap().clone();
    stack.reverse();
    if let Some(i) = stack.iter().position(|&x| below != 0 && w(x).sdl_id as isize == below) {
        stack.drain(..=i);
    }
    stack.into_iter().find(|&x| view_mouse_in_rect(0, 0, p, w(x).frame)).map_or(0, |x| w(x).sdl_id as isize)
}
/// Pointer moves go to the tracking areas below the pointer, everything else as in the player.
extern "C" fn win_send(this: Id, cmd: Sel, event: Id) {
    let e = ev(event);
    if e.kind != 5 {
        return win_send_event(this, cmd, event);
    }
    for owner in update_tracking(this, Some(e.location), e.modifiers) {
        msg1(owner, sel("mouseMoved:"), event);
    }
}

// ---- views ----------------------------------------------------------------------------------

fn flipped(view: Id) -> bool {
    view != 0 && msg0(view, sel("isFlipped")) & 0xFF != 0
}
/// A point of the superview (of the window, for its content) as the view counts it. Each view has its origin at the bottom left,
/// or at the top left when it is flipped.
fn into_view(view: Id, p: Point) -> Point {
    let f = v(view).frame;
    let y = p.y - f.origin.y;
    Point { x: p.x - f.origin.x, y: if flipped(view) == flipped(v(view).superview) { y } else { f.size.h - y } }
}
fn out_of_view(view: Id, p: Point) -> Point {
    let f = v(view).frame;
    let y = if flipped(view) == flipped(v(view).superview) { p.y } else { f.size.h - p.y };
    Point { x: p.x + f.origin.x, y: y + f.origin.y }
}
pub fn to_window(mut view: Id, mut p: Point) -> Point {
    while view != 0 {
        p = out_of_view(view, p);
        view = v(view).superview;
    }
    p
}
fn from_window(view: Id, p: Point) -> Point {
    if view == 0 { p } else { into_view(view, from_window(v(view).superview, p)) }
}
/// A view's rectangle in its window, origin at the bottom left.
pub fn place(view: Id) -> Rect {
    let size = v(view).frame.size;
    corners(to_window(view, Point::default()), to_window(view, Point { x: size.w, y: size.h }))
}
/// The part of `place` that the views around it leave visible: a Mac cuts a view off at the edges of what holds it.
pub fn visible(view: Id) -> Rect {
    let (mut r, mut up) = (place(view), v(view).superview);
    while up != 0 {
        r = common(r, place(up));
        up = v(up).superview;
    }
    r
}
fn common(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.origin.x.max(b.origin.x), a.origin.y.max(b.origin.y));
    let (right, top) = ((a.origin.x + a.size.w).min(b.origin.x + b.size.w), (a.origin.y + a.size.h).min(b.origin.y + b.size.h));
    Rect::new(x, y, (right - x).max(0.0), (top - y).max(0.0))
}
fn corners(a: Point, b: Point) -> Rect {
    Rect::new(a.x.min(b.x), a.y.min(b.y), (a.x - b.x).abs(), (a.y - b.y).abs())
}
extern "C" fn view_point_from(this: Id, _: Sel, p: Point, from: Id) -> Point {
    from_window(this, to_window(from, p))
}
extern "C" fn view_point_to(this: Id, _: Sel, p: Point, to: Id) -> Point {
    from_window(to, to_window(this, p))
}
fn convert_rect(r: Rect, from: Id, to: Id) -> Rect {
    let end = Point { x: r.origin.x + r.size.w, y: r.origin.y + r.size.h };
    corners(from_window(to, to_window(from, r.origin)), from_window(to, to_window(from, end)))
}
extern "C" fn view_rect_from(this: Id, _: Sel, r: Rect, from: Id) -> Rect {
    convert_rect(r, from, this)
}
extern "C" fn view_rect_to(this: Id, _: Sel, r: Rect, to: Id) -> Rect {
    convert_rect(r, this, to)
}
extern "C" fn view_hit(this: Id, cmd: Sel, p: Point) -> Id {
    if v(this).hidden || !view_mouse_in_rect(0, 0, p, v(this).frame) {
        return 0;
    }
    let inside = into_view(this, p);
    v(this).subviews.clone().into_iter().rev().map(|sub| hit(sub, cmd, inside)).find(|&h| h != 0).unwrap_or(this)
}
fn hit(view: Id, cmd: Sel, p: Point) -> Id {
    unsafe { send!(extern "C" fn(Id, Sel, Point) -> Id)(view, cmd, p) }
}
/// The view of a window's content under a point.
pub fn view_at(content: Id, p: Point) -> Id {
    if content == 0 { 0 } else { hit(content, sel("hitTest:"), p) }
}
/// Every tracking area below a view, with its place in the window.
pub fn tracking_areas(view: Id, out: &mut Vec<(Id, Rect)>) {
    const IN_VISIBLE_RECT: usize = 0x200;
    let Some(st) = view_state(view).filter(|st| !st.hidden) else { return };
    for &area in &st.tracking {
        if let Some(t) = state::<Tracking>(area) {
            out.push((area, if t.options & IN_VISIBLE_RECT != 0 { place(view) } else { convert_rect(t.rect, view, 0) }));
        }
    }
    for &sub in &st.subviews {
        tracking_areas(sub, out);
    }
}
/// The topmost tracking area at `p` whose owner chooses the pointer there, and that owner.
pub fn picks_pointer(content: Id, p: Point) -> Option<(Id, Id)> {
    let mut areas = Vec::new();
    tracking_areas(content, &mut areas);
    areas.iter().rev().filter(|a| a.1.contains(p)).find_map(|&(area, _)| {
        let t = state::<Tracking>(area).filter(|t| t.options & CURSOR_UPDATE != 0 && t.owner != 0)?;
        responds(isa(t.owner), sel("cursorUpdate:")).then_some((area, t.owner))
    })
}
fn frame_changed(view: Id) {
    let note = msg_n(class_named("NSNotification").unwrap() as Id, sel("notificationWithName:object:userInfo:"), &[s("NSViewFrameDidChangeNotification"), view, 0]);
    msg1(msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter")), sel("postNotification:"), note);
    soil(v(view).window);
}
extern "C" fn view_set_origin(this: Id, _: Sel, p: Point) {
    let old = std::mem::replace(&mut v(this).frame.origin, p);
    if old != p {
        frame_changed(this);
    }
}
extern "C" fn view_set_size(this: Id, cmd: Sel, size: Size) {
    let old = v(this).frame.size;
    view_set_frame_size(this, cmd, size);
    if old != size {
        frame_changed(this);
        needs_display(this);
    }
}
extern "C" fn view_set_hidden(this: Id, _: Sel, hidden: bool) {
    if std::mem::replace(&mut v(this).hidden, hidden) == hidden {
        return;
    }
    let told = if hidden { "viewDidHide" } else { "viewDidUnhide" };
    if responds(isa(this), sel(told)) {
        msg0(this, sel(told));
    }
    if !hidden {
        display_tree(this);
    }
    soil(v(this).window);
}
extern "C" fn view_hidden_here(mut this: Id, _: Sel) -> bool {
    while this != 0 {
        if v(this).hidden {
            return true;
        }
        this = v(this).superview;
    }
    false
}
extern "C" fn view_bounds_of(this: Id, _: Sel) -> Rect {
    Rect { origin: Point::default(), size: v(this).frame.size }
}
extern "C" fn win_set_content(this: Id, _: Sel, view: Id) {
    if view != 0 {
        view_remove(view, 0);
    }
    let old = std::mem::replace(&mut w(this).content, retain(view));
    if old != 0 {
        set_view_window(old, 0);
        release(old);
    }
    if view != 0 {
        let fill = unsafe { send!(extern "C" fn(Id, Sel, Rect)) };
        fill(view, sel("setFrame:"), Rect { origin: Point::default(), size: content_size(this) });
        set_view_window(view, this);
        display_tree(view);
    }
    soil(this);
}
/// As in the player, but the view hears of it before and after.
extern "C" fn view_add(this: Id, cmd: Sel, sub: Id) {
    msg1(sub, sel("viewWillMoveToSuperview:"), this);
    view_add_subview(this, cmd, sub);
    msg0(sub, sel("viewDidMoveToSuperview"));
    display_tree(sub);
}
extern "C" fn view_remove(this: Id, cmd: Sel) {
    let (parent, window) = (v(this).superview, v(this).window);
    if parent != 0 {
        retain(this);
        if window != 0 {
            let mut at = w(window).first_responder;
            while at != this && at != window && at != 0 {
                at = view_state(at).map_or(0, |st| st.superview);
            }
            if at == this {
                win_make_first_responder(window, 0, 0);
            }
        }
        msg1(this, sel("viewWillMoveToSuperview:"), 0);
        view_remove_from_superview(this, cmd);
        msg0(this, sel("viewDidMoveToSuperview"));
        release(this);
        soil(window);
    }
}
/// -addSubview:positioned:relativeTo:: 1 above, -1 below `other`, or everything.
extern "C" fn view_add_positioned(this: Id, cmd: Sel, sub: Id, where_: isize, other: Id) {
    view_add(this, cmd, sub);
    let subs = &mut v(this).subviews;
    subs.retain(|&x| x != sub);
    let next_to = subs.iter().position(|&x| x == other);
    let at = if where_ < 0 { next_to.unwrap_or(0) } else { next_to.map_or(subs.len(), |i| i + 1) };
    subs.insert(at, sub);
    soil(v(this).window);
}

// ---- layers and drawing -----------------------------------------------------------------------

/// A CGPath made of rectangles (Qt's window masks are).
struct Path(Vec<Rect>);
extern "C" fn path_new() -> Id {
    let path = create_instance(class_named("NSObject").unwrap());
    set_state(path, Path(Vec::new()));
    path
}
extern "C" fn path_add_rect(path: Id, by: *const Affine, r: Rect) {
    if let Some(p) = state::<Path>(path) {
        p.0.push(unsafe { by.as_ref() }.map_or(r, |&t| affine_rect(r, t)));
    }
}
/// The shape a window is cut to, in points from its top left corner; `None`: it is whole.
fn mask(window: Id) -> Option<&'static [Rect]> {
    let layer = view_state(w(window).content)?.layer;
    let mask = if layer != 0 { get(layer, sel("mask")) } else { 0 };
    let path = if mask != 0 { get(mask, sel("path")) } else { 0 };
    state::<Path>(path).map(|p| &p.0[..])
}
extern "C" fn layer_set_mask(this: Id, cmd: Sel, mask: Id) {
    set_object(this, cmd, mask);
    if let Some(l) = state::<Layer>(this).filter(|l| l.view != 0) {
        soil(v(l.view).window);
    }
}
/// Lets the mouse through where a window is cut away, and through all of one that is faded out, as on a Mac.
fn shape(window: Id) {
    const UNSEEN: f64 = 0.05;
    let st = w(window);
    let left = if win_alpha(window, 0 as Sel) < UNSEEN { Some(&[][..]) } else { mask(window) };
    let new = left.map(|rects| (st.frame.size, rects.to_vec()));
    if st.sdl.is_null() || new == st.cut {
        return;
    }
    let k = point_scale();
    let parts: Option<Vec<_>> = left.map(|rects| rects.iter().map(|&r| scaled(r, k)).collect());
    if crate::metal::child::wayland() {
        crate::metal::child::takes_mouse(st.sdl, parts.as_deref());
    } else {
        let (wide, high) = (((st.frame.size.w * k) as i32).max(1), ((st.frame.size.h * k) as i32).max(1));
        let mut pixels = vec![0u32; (wide * high) as usize];
        unsafe {
            let picture = parts.map_or(std::ptr::null_mut(), |parts| {
                let s = sdl::SDL_CreateSurfaceFrom(wide, high, sdl::PIXELFORMAT_ARGB8888, pixels.as_mut_ptr().cast(), wide * 4);
                parts.iter().for_each(|r| _ = sdl::SDL_FillSurfaceRect(s, r, !0));
                s
            });
            if !sdl::SDL_SetWindowShape(st.sdl, picture) {
                eprintln!("starlight-rt: window shape: {}", sdl::error());
            }
            if !picture.is_null() {
                sdl::SDL_DestroySurface(picture);
            }
        }
    }
    st.cut = new;
    soil(window); // the desktop hears of it with the next picture
}
/// A rectangle measured from the top left, in pixels.
fn scaled(r: Rect, k: f64) -> sdl::Rect {
    let round = |v: f64| (v * k).round() as i32;
    let (x, y) = (round(r.origin.x), round(r.origin.y));
    sdl::Rect { x, y, w: round(r.origin.x + r.size.w) - x, h: round(r.origin.y + r.size.h) - y }
}

struct Layer {
    contents: Id,
    scale: f64,
    view: Id,
}
impl Drop for Layer {
    fn drop(&mut self) {
        used(self.contents, -1);
        release(self.contents);
    }
}
/// Of a plain CALayer only: an object holds one kind of state, and a Metal layer has its own.
fn layer(this: Id) -> &'static mut Layer {
    if state::<Layer>(this).is_none() {
        set_state(this, Layer { contents: 0, scale: 1.0, view: 0 });
    }
    state::<Layer>(this).unwrap()
}
extern "C" fn layer_contents(this: Id, _: Sel) -> Id {
    layer(this).contents
}
extern "C" fn layer_set_contents(this: Id, _: Sel, contents: Id) {
    used(contents, 1);
    let old = std::mem::replace(&mut layer(this).contents, retain(contents));
    let view = layer(this).view;
    if view != 0 {
        match state::<Surface>(old).filter(|_| old != contents).zip(state::<Surface>(contents)).and_then(|(a, b)| changed_rows(a, b)) {
            // Most pictures repeat the last one but for a blinking cursor or the like.
            Some(rows) if rows.is_empty() => (),
            Some(rows) => {
                let (r, scale) = (place(view), layer(this).scale.max(0.1));
                let high = rows.len() as f64 / scale;
                let top = r.origin.y + r.size.h - rows.start as f64 / scale;
                soil_part(v(view).window, Some(Rect::new(r.origin.x, top - high, r.size.w, high)));
            }
            None => soil(v(view).window),
        }
    }
    used(old, -1);
    release(old);
}
extern "C" fn layer_scale(this: Id, _: Sel) -> f64 {
    layer(this).scale
}
extern "C" fn layer_set_scale(this: Id, _: Sel, scale: f64) {
    layer(this).scale = scale;
}
/// Studio also sends it to its Metal layers. They draw by themselves, and `layer` would wipe what `metal::layer` keeps in them.
extern "C" fn layer_needs_display(this: Id, _: Sel) {
    if let Some(l) = state::<Layer>(this) {
        needs_display(l.view);
    }
}

extern "C" fn view_make_layer(_this: Id, _: Sel) -> Id {
    msg0(class_named("CALayer").unwrap() as Id, sel("layer"))
}
extern "C" fn view_set_wants_layer(this: Id, _: Sel, yes: bool) {
    v(this).wants_layer = yes;
    if yes && v(this).layer == 0 {
        let new = msg0(this, sel("makeBackingLayer"));
        msg1(this, sel("setLayer:"), new);
    }
}
extern "C" fn view_set_layer(this: Id, cmd: Sel, new: Id) {
    let old = v(this).layer;
    if old != 0 && old != new && class_name(isa(old)) == "CALayer" {
        layer(old).view = 0;
    } else if old != new {
        crate::metal::layer_detached(old);
    }
    super::view_set_layer(this, cmd, new);
    if new != 0 && class_name(isa(new)) == "CALayer" {
        layer(new).view = this;
        needs_display(this);
    }
}

/// Views whose contents are out of date (retained), and windows whose picture is.
static NEEDS: Mutex<Vec<Id>> = Mutex::new(Vec::new());
/// A window to paint, and the part that changed (None: all).
type Dirty = (Id, Option<Rect>);
static DIRTY: Mutex<Vec<Dirty>> = Mutex::new(Vec::new());

fn needs_display(view: Id) {
    let mut all = NEEDS.lock().unwrap();
    if view != 0 && !all.contains(&view) {
        all.push(retain(view));
        drop(all);
        if !runloop::is_main_thread() {
            runloop::wake_main();
        }
    }
}
fn display_tree(view: Id) {
    if view != 0 {
        needs_display(view);
        v(view).subviews.clone().into_iter().for_each(display_tree);
    }
}
/// A 3D view has its first picture (it may be gone by now).
pub fn soil_view(view: Id) {
    let window = view_state(view).map_or(0, |v| v.window);
    if app().windows.contains(&window) {
        soil(window);
    }
}
/// A view is gone: its layer may live on, without it.
pub fn let_go_of_layer(old: Id) {
    if old != 0 && class_name(isa(old)) == "CALayer" {
        layer(old).view = 0;
    }
    crate::metal::layer_detached(old);
    release(old);
}
pub fn soil(window: Id) {
    soil_part(window, None);
}
fn soil_part(window: Id, part: Option<Rect>) {
    let mut all = DIRTY.lock().unwrap();
    if let Some((_, known)) = all.iter_mut().find(|x| x.0 == window) {
        *known = known.zip(part).map(|(a, b)| corners(
            Point { x: a.origin.x.min(b.origin.x), y: a.origin.y.min(b.origin.y) },
            Point { x: (a.origin.x + a.size.w).max(b.origin.x + b.size.w), y: (a.origin.y + a.size.h).max(b.origin.y + b.size.h) },
        ));
    } else if window != 0 {
        all.push((window, part));
    }
}
extern "C" fn view_set_needs_display(this: Id, _: Sel, yes: bool) {
    if yes {
        needs_display(this);
    }
}
extern "C" fn view_set_needs_display_in(this: Id, _: Sel, _r: Rect) {
    needs_display(this);
}
extern "C" fn view_needs_display(this: Id, _: Sel) -> bool {
    NEEDS.lock().unwrap().contains(&this)
}
extern "C" fn view_display(this: Id, _: Sel) {
    let mine = {
        let mut all = NEEDS.lock().unwrap();
        all.iter().position(|&x| x == this).map(|i| all.remove(i))
    };
    display(this);
    release(mine.unwrap_or(0));
}
/// Lets a view fill its layer, if it is on the screen (`show` asks again for the others).
fn display(view: Id) {
    let st = v(view);
    if st.layer == 0 || !window_state(st.window).is_some_and(|w| w.visible) || view_hidden_here(view, 0) {
        return;
    }
    if responds(isa(view), sel("displayLayer:")) {
        msg1(view, sel("displayLayer:"), st.layer);
    }
}
/// `STARLIGHT_DEBUG_DESK=1`
pub fn debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(feature = "dev") && *ON.get_or_init(|| std::env::var_os("STARLIGHT_DEBUG_DESK").is_some())
}
/// While debugging: every 3 s the windows and their views, with what each one shows.
fn debug_tree() {
    static LAST: Mutex<f64> = Mutex::new(0.0);
    if !debug() || runloop::now() - *LAST.lock().unwrap() < 3.0 {
        return;
    }
    *LAST.lock().unwrap() = runloop::now();
    fn tree(view: Id, depth: usize) {
        let st = v(view);
        let l = st.layer;
        let shows = if l == 0 { "no layer".to_owned() } else if class_name(isa(l)) != "CALayer" { class_name(isa(l)) } else {
            state::<Surface>(layer(l).contents).map_or("empty".into(), |s| format!("{}x{} at {}", s.wide, s.high, layer(l).scale))
        };
        let f = st.frame;
        eprintln!("  {:indent$}{} {:.0},{:.0} {:.0}x{:.0}{}: {shows}", "", class_name(isa(view)), f.origin.x, f.origin.y, f.size.w, f.size.h, if st.hidden { " hidden" } else { "" }, indent = depth * 2);
        st.subviews.iter().for_each(|&sub| tree(sub, depth + 1));
    }
    for &window in &app().windows {
        let st = w(window);
        let f = st.frame;
        let alpha = match get(window, sel("alphaBits")) {
            0 => String::new(),
            bits => format!(" alpha {}", f64::from_bits(bits as u64)),
        };
        eprintln!("desk: {} {:?} {:.0},{:.0} {:.0}x{:.0} level {} style {:#x}{}{}{}{}{alpha}", class_name(isa(window)), st.title, f.origin.x, f.origin.y, f.size.w, f.size.h,
            get(window, sel("level")) as isize, st.style, if st.visible { " visible" } else { "" }, if app().key_window == window { " key" } else { "" },
            if get(window, sel("opaque")) & 0xFF == 0 { " see-through" } else { "" }, if get(window, sel("ignoresMouseEvents")) & 0xFF != 0 { " no-mouse" } else { "" });
        if st.content != 0 {
            tree(st.content, 0);
        }
    }
}
/// The last thing before the run loop sleeps, as Core Animation does it: views draw, windows show it. True when more came up.
pub fn draw() -> bool {
    menubar::refresh();
    let views = std::mem::take(&mut *NEEDS.lock().unwrap());
    for view in views {
        display(view);
        release(view);
    }
    let windows = std::mem::take(&mut *DIRTY.lock().unwrap());
    windows.into_iter().for_each(|(window, part)| paint(window, part));
    debug_tree();
    POSTED.load(Acquire) || !NEEDS.lock().unwrap().is_empty()
}
/// SDL_Surface, as far as it is read here.
#[repr(C)]
struct Picture {
    flags: u32,
    format: u32,
    w: i32,
    h: i32,
}
/// The size in pixels of a window's surface.
pub fn surface_size(surface: *mut sdl::Surface) -> (i32, i32) {
    let p = unsafe { &*(surface as *const Picture) };
    (p.w, p.h)
}
/// One view's picture on its way to the window's surface (null: a 3D view, whose own surface shows through a hole).
struct Part {
    source: *mut sdl::Surface,
    from: sdl::Rect,
    to: sdl::Rect,
    solid: bool,
    /// The 3D view's layer.
    layer: Id,
}
fn covers(a: &sdl::Rect, b: &sdl::Rect) -> bool {
    a.x <= b.x && a.y <= b.y && a.x + a.w >= b.x + b.w && a.y + a.h >= b.y + b.h
}
fn overlap(a: &sdl::Rect, b: &sdl::Rect) -> sdl::Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    sdl::Rect { x, y, w: ((a.x + a.w).min(b.x + b.w) - x).max(0), h: ((a.y + a.h).min(b.y + b.h) - y).max(0) }
}
/// Copies what changed in a window (`None`: all of it) onto the screen, back to front, without what lies hidden: Studio
/// stacks five views as large as its window.
fn paint(window: Id, changed: Option<Rect>) {
    let st = w(window);
    if !st.visible || st.sdl.is_null() {
        return;
    }
    super::gl::let_sdl_switch();
    shape(window);
    unsafe {
        let screen = sdl::SDL_GetWindowSurface(st.sdl);
        if screen.is_null() {
            eprintln!("starlight-rt: window surface: {}", sdl::error());
            return;
        }
        let size = &*(screen as *const Picture);
        let k = f64::from(size.w) / st.frame.size.w.max(1.0);
        let mut area = sdl::Rect { x: 0, y: 0, w: size.w, h: size.h };
        let cut = mask(window);
        if get(window, sel("opaque")) & 0xFF == 0 || cut.is_some() {
            sdl::SDL_ClearSurface(screen, 0.0, 0.0, 0.0, 0.0); // the whole surface, always
        } else if let Some(r) = changed {
            let (x, y) = (r.origin.x * k, (st.frame.size.h - r.origin.y - r.size.h) * k);
            let (left, top) = (x.floor() as i32 - 1, y.floor() as i32 - 1);
            area = overlap(&area, &sdl::Rect { x: left, y: top, w: (x + r.size.w * k).ceil() as i32 + 1 - left, h: (y + r.size.h * k).ceil() as i32 + 1 - top });
        }
        let mut parts = Vec::new();
        gather(st.content, st.frame.size.h, k, st.glass, &mut parts);
        crate::metal::painted(st.sdl_id);
        let below = crate::metal::child::wayland(); // where 3D views lie; else above the window
        if !below {
            for (i, p) in parts.iter().enumerate().filter(|(_, p)| p.layer != 0) {
                let front = parts[i + 1..].iter().filter(|over| over.solid).map(|over| overlap(&over.to, &p.to)).filter(|r| r.w > 0 && r.h > 0);
                crate::metal::uncover(p.layer, front.map(|r| [r.x, r.y, r.w, r.h]).collect());
            }
        }
        if menubar::strip(window) > 0.0
            && let Some((pixels, wide, high)) = menubar::picture(size.w as u32, k)
        {
            let all = sdl::Rect { x: 0, y: 0, w: *wide as i32, h: *high as i32 };
            let source = sdl::SDL_CreateSurfaceFrom(all.w, all.h, sdl::PIXELFORMAT_ARGB8888, pixels.as_mut_ptr().cast(), all.w * 4);
            sdl::SDL_SetSurfaceBlendMode(source, 0);
            parts.push(Part { source, from: sdl::Rect { ..all }, to: all, solid: true, layer: 0 });
        }
        let areas = cut.map_or_else(|| vec![sdl::Rect { ..area }], |rects| rects.iter().map(|&r| overlap(&scaled(r, k), &area)).collect());
        for area in &areas {
            sdl::SDL_SetSurfaceClipRect(screen, area);
            for (i, p) in parts.iter().enumerate() {
                let seen = overlap(&p.to, area);
                if p.source.is_null() {
                    if below {
                        sdl::SDL_FillSurfaceRect(screen, &seen, 0); // a hole
                    }
                } else if seen.w > 0 && seen.h > 0 && !parts[i + 1..].iter().any(|over| over.solid && covers(&over.to, &seen)) {
                    if (p.from.w, p.from.h) == (p.to.w, p.to.h) {
                        sdl::SDL_BlitSurface(p.source, &p.from, screen, &p.to);
                    } else {
                        sdl::SDL_BlitSurfaceScaled(p.source, &p.from, screen, &p.to, sdl::SCALEMODE_LINEAR);
                    }
                }
            }
        }
        parts.iter().filter(|p| !p.source.is_null()).for_each(|p| sdl::SDL_DestroySurface(p.source));
        if !sdl::SDL_UpdateWindowSurfaceRects(st.sdl, &area, 1) {
            eprintln!("starlight-rt: window picture: {}", sdl::error());
        }
    }
}
/// `glass`: the window's surface has transparency, so opaque pictures must say that they are.
fn gather(view: Id, high: f64, k: f64, glass: bool, out: &mut Vec<Part>) {
    const NONE: u32 = 0;
    const PREMULTIPLIED: u32 = 0x10;
    let Some(st) = view_state(view).filter(|st| !st.hidden) else { return };
    let picture = if st.layer != 0 && class_name(isa(st.layer)) == "CALayer" { state::<Surface>(layer(st.layer).contents) } else { None };
    if let Some(p) = picture {
        let r = place(view);
        let scale = layer(st.layer).scale.max(0.1);
        // The picture sits at the view's top left and is cut off there: Qt keeps bigger ones when a window shrinks.
        let (pw, ph) = ((r.size.w * scale).min(p.wide as f64), (r.size.h * scale).min(p.high as f64));
        let from = sdl::Rect { x: 0, y: 0, w: pw as i32, h: ph as i32 };
        let to = sdl::Rect {
            x: (r.origin.x * k).round() as i32,
            y: ((high - r.origin.y - r.size.h) * k).round() as i32,
            w: (pw / scale * k).round() as i32,
            h: (ph / scale * k).round() as i32,
        };
        let solid = st.superview == 0 || msg0(view, sel("isOpaque")) & 0xFF != 0;
        unsafe {
            let format = if glass && solid { sdl::PIXELFORMAT_XRGB8888 } else { sdl::PIXELFORMAT_ARGB8888 };
            let source = sdl::SDL_CreateSurfaceFrom(p.wide as i32, p.high as i32, format, p.bytes.as_mut_ptr().cast(), p.row as i32);
            sdl::SDL_SetSurfaceBlendMode(source, if solid { NONE } else { PREMULTIPLIED });
            out.push(Part { source, from, to, solid, layer: 0 });
        }
    }
    if st.layer != 0 && class_name(isa(st.layer)) == "CAMetalLayer" {
        let r = visible(view);
        let round = |v: f64| (v * k).round() as i32;
        let (x, y) = (round(r.origin.x), round(high - r.origin.y - r.size.h));
        let to = sdl::Rect { x, y, w: round(r.origin.x + r.size.w) - x, h: round(high - r.origin.y) - y };
        // A view that has not drawn yet shows what lies below it, as on a Mac.
        if crate::metal::follow(st.layer, view) {
            out.push(Part { source: std::ptr::null_mut(), from: sdl::Rect { ..to }, to, solid: false, layer: st.layer });
        }
    }
    for &sub in &st.subviews {
        gather(sub, high, k, glass, out);
    }
}

// ---- IOSurface: pixels in memory (blue, green, red, alpha) ----

struct Surface {
    wide: usize,
    high: usize,
    row: usize,
    /// 16 bytes each: Qt's drawing wants its rows aligned.
    bytes: Vec<u128>,
    /// How many layers show it.
    uses: isize,
}
/// The rows in which two pictures of one size differ.
fn changed_rows(a: &Surface, b: &Surface) -> Option<std::ops::Range<usize>> {
    if (a.wide, a.high, a.row) != (b.wide, b.high, b.row) || !a.row.is_multiple_of(16) {
        return None;
    }
    let differs = |y: &usize| a.bytes[y * a.row / 16..(y + 1) * a.row / 16] != b.bytes[y * a.row / 16..(y + 1) * a.row / 16];
    let first = (0..a.high).find(differs).unwrap_or(0);
    Some(first..(first..a.high).rfind(differs).map_or(first, |y| y + 1))
}
fn used(surface: Id, by: isize) {
    if let Some(s) = state::<Surface>(surface) {
        s.uses += by;
    }
}
extern "C" fn surface_create(properties: Id) -> Id {
    let value = |key: &str| {
        let k = nsstring(key);
        let n = dict(properties).and_then(|d| d.get(k)).map_or(0, |n| num(n).into_f64() as usize);
        release(k);
        n
    };
    let (wide, high) = (value("kIOSurfaceWidth"), value("kIOSurfaceHeight"));
    let row = value("kIOSurfaceBytesPerRow").max(wide * 4);
    let size = value("kIOSurfaceAllocSize").max(row * high);
    let obj = new_of("NSObject");
    set_state(obj, Surface { wide, high, row, bytes: vec![0; size.div_ceil(16)], uses: 0 });
    obj
}
/// A web page's new picture, `scale` pixels per point, as its view's contents.
pub fn show_page(view: Id, pixels: Vec<u8>, wide: usize, high: usize, scale: f64) {
    if v(view).layer == 0 {
        let new = view_make_layer(view, 0);
        view_set_layer(view, 0, new);
    }
    let picture = new_of("NSObject");
    set_state(picture, Surface { wide, high, row: wide * 4, bytes: pixels.chunks(16).map(|c| {
        let mut word = [0; 16];
        word[..c.len()].copy_from_slice(c);
        u128::from_le_bytes(word)
    }).collect(), uses: 0 });
    let l = v(view).layer;
    layer(l).scale = scale;
    layer_set_contents(l, 0, picture);
    release(picture);
}
extern "C" fn surface_base(this: Id) -> *mut u128 {
    state::<Surface>(this).map_or(std::ptr::null_mut(), |s| s.bytes.as_mut_ptr())
}
extern "C" fn surface_row(this: Id) -> usize {
    state::<Surface>(this).map_or(0, |s| s.row)
}
extern "C" fn surface_wide(this: Id) -> usize {
    state::<Surface>(this).map_or(0, |s| s.wide)
}
extern "C" fn surface_high(this: Id) -> usize {
    state::<Surface>(this).map_or(0, |s| s.high)
}
extern "C" fn surface_in_use(this: Id) -> bool {
    state::<Surface>(this).is_some_and(|s| s.uses > 0)
}
extern "C" fn surface_align(property: Id, value: usize) -> usize {
    if string(property) == "kIOSurfaceBytesPerRow" { value.next_multiple_of(64) } else { value }
}
extern "C" fn surface_maximum(_property: Id) -> usize {
    16384
}
extern "C" fn done() -> i32 {
    0
}

// ---- display links ----------------------------------------------------------------------------

/// CVDisplayLink, ticking on the main thread: Qt sends the ticks of any other thread there anyway.
struct Link {
    call: usize,
    context: usize,
    running: Option<Arc<AtomicBool>>,
}
extern "C" fn link_create(_display: u32, out: *mut Id) -> i32 {
    let obj = new_of("NSObject");
    set_state(obj, Link { call: 0, context: 0, running: None });
    unsafe { *out = obj };
    0
}
extern "C" fn link_callback(link: Id, call: usize, context: usize) -> i32 {
    if let Some(l) = state::<Link>(link) {
        (l.call, l.context) = (call, context);
    }
    0
}
extern "C" fn link_tick(_timer: usize, link: usize) {
    let Some(l) = state::<Link>(link).filter(|l| l.call != 0) else { return };
    let time = [0u64; 8]; // a CVTimeStamp nobody reads
    let mut flags = 0u64;
    let call: extern "C" fn(Id, *const u64, *const u64, u64, *mut u64, usize) -> i32 = unsafe { std::mem::transmute(l.call) };
    call(link, time.as_ptr(), time.as_ptr(), 0, &mut flags, l.context);
}
extern "C" fn link_start(link: Id) -> i32 {
    if let Some(l) = state::<Link>(link).filter(|l| l.running.is_none()) {
        let every = 1.0 / refresh_rate();
        l.running = Some(runloop::add_timer(every, every, true, runloop::Action::Callback(link_tick, link), 0));
    }
    0
}
extern "C" fn link_stop(link: Id) -> i32 {
    if let Some(running) = state::<Link>(link).and_then(|l| l.running.take()) {
        running.store(false, Release);
    }
    0
}
extern "C" fn link_running(link: Id) -> bool {
    state::<Link>(link).is_some_and(|l| l.running.is_some())
}
extern "C" fn link_release(link: Id) {
    link_stop(link);
    release(link);
}

// ---- SDL's events -------------------------------------------------------------------------------

/// What differs from the player's handling; false for the rest (keys, the theme, quitting).
/// Offers the event to the web page in the window. A page gets clicks only where nothing covers it; pointer moves go on
/// to the program as well, whose tracking areas lie below the page.
fn page(e: &sdl::Event, window: Id) -> bool {
    let kind = e.kind();
    if modal().last().is_some_and(|m| m.window != window) {
        return false;
    }
    let under = |x: usize, y: usize| {
        let (k, st) = (point_scale(), w(window));
        view_at(st.content, Point { x: f64::from(e.f32(x)) / k, y: st.frame.size.h - f64::from(e.f32(y)) / k })
    };
    let view = match kind {
        sdl::EVENT_MOUSE_BUTTON_DOWN => under(28, 32),
        sdl::EVENT_MOUSE_WHEEL => under(36, 40),
        _ => 0,
    };
    if view != 0 && !webpanel::shows(view) || !webpanel::handle(e, window) {
        return false;
    }
    if kind == sdl::EVENT_MOUSE_BUTTON_DOWN && w(window).first_responder != view {
        win_make_first_responder(window, 0, view);
    }
    kind != sdl::EVENT_MOUSE_MOTION || e.u32(24) != 0
}
pub fn handle(e: &sdl::Event, window: Id) -> bool {
    if e.kind() == sdl::EVENT_CLIPBOARD_UPDATE {
        pasteboard::changed();
        return true;
    }
    if panels::handle(e) || menubar::handle(e, window) || pasteboard::from_desktop(e, window) || window != 0 && page(e, window) {
        return true;
    }
    let kind = e.kind();
    if kind == sdl::EVENT_WINDOW_FOCUS_LOST && window == 0 {
        return true;
    }
    if window == 0 {
        return false;
    }
    let k = point_scale();
    let mods = ev_class_modifiers(0, 0);
    let high = w(window).frame.size.h;
    let at = |x: usize, y: usize| LOCKED_AT.lock().unwrap().unwrap_or(Point { x: f64::from(e.f32(x)) / k, y: high - f64::from(e.f32(y)) / k });
    let base = |kind: usize, location: Point| Event {
        kind, window, location, modifiers: mods, key_code: 0, chars: String::new(), chars_plain: String::new(),
        repeat: false, delta: Point::default(), button: 0, clicks: 0, timestamp: uptime(), precise: false, tracking: 0,
    };
    let here = |p: Point| {
        MOUSE_WINDOW.store(window, Release);
        *MOUSE.lock().unwrap() = p;
    };
    match kind {
        sdl::EVENT_MOUSE_MOTION => {
            let p = at(28, 32);
            here(p);
            let buttons = e.u32(24);
            let (kind, button) = if buttons & 1 != 0 { (6, 0) } else if buttons & 4 != 0 { (7, 1) } else if buttons & 2 != 0 { (27, 2) } else { (5, 0) };
            let mut event = base(kind, p);
            event.button = button;
            let warped = std::mem::take(&mut *WARPED.lock().unwrap());
            JUMP.lock().unwrap().take(); // SDL has it in its own numbers
            event.delta = Point { x: f64::from(e.f32(36)) / k + warped.x, y: f64::from(e.f32(40)) / k + warped.y };
            post(make_event(event));
        }
        sdl::EVENT_MOUSE_BUTTON_DOWN | sdl::EVENT_MOUSE_BUTTON_UP => {
            let (button, down) = (e.0[24], e.0[25] != 0);
            let p = at(28, 32);
            here(p);
            let (kind, number_) = match button {
                1 => (if down { 1 } else { 2 }, 0),
                3 => (if down { 3 } else { 4 }, 1),
                b => (if down { 25 } else { 26 }, if b == 2 { 2 } else { isize::from(b) - 1 }),
            };
            let bit = 1usize << number_;
            if down { MOUSE_BUTTONS.fetch_or(bit, Relaxed) } else { MOUSE_BUTTONS.fetch_and(!bit, Relaxed) };
            let mut event = base(kind, p);
            event.button = number_;
            event.clicks = isize::from(e.0[26]);
            if down && debug() {
                let views = std::iter::successors(Some(view_at(w(window).content, p)).filter(|&v| v != 0), |&v| view_state(v).map(|v| v.superview).filter(|&s| s != 0));
                let names: Vec<_> = views.take(4).map(|v| { let f = self::v(v).frame; format!("{} {}x{}", class_name(isa(v)), f.size.w, f.size.h) }).collect();
                eprintln!("desk: press at {},{} on {}; dialogs {}", p.x, p.y, names.join(" in "), modal().len());
            }
            post(make_event(event));
        }
        sdl::EVENT_MOUSE_WHEEL => {
            let (x, y) = (f64::from(e.f32(24)), f64::from(e.f32(28)));
            let mut event = base(22, *MOUSE.lock().unwrap());
            // A wheel turns in whole notches; a touchpad sends parts of one, which count as pixels (60 for a notch).
            event.precise = x.fract() != 0.0 || y.fract() != 0.0;
            let unit = if event.precise { 60.0 } else { 1.0 };
            event.delta = Point { x: x * unit, y: y * unit };
            post(make_event(event));
        }
        sdl::EVENT_WINDOW_MOUSE_LEAVE => {
            update_tracking(window, None, mods);
        }
        sdl::EVENT_WINDOW_EXPOSED => soil(window),
        sdl::EVENT_WINDOW_RESIZED => {
            let size = Size { w: f64::from(e.i32(20)) / k, h: f64::from(e.i32(24)) / k };
            put(window, grown(w(window).frame, size));
            soil(window); // SDL's surface is a new one
        }
        sdl::EVENT_WINDOW_PIXEL_SIZE_CHANGED | sdl::EVENT_WINDOW_DISPLAY_SCALE_CHANGED => {
            window_notify(window, "NSWindowDidChangeBackingPropertiesNotification", "windowDidChangeBackingProperties:");
            display_tree(w(window).content);
            soil(window);
        }
        sdl::EVENT_WINDOW_MINIMIZED => window_notify(window, "NSWindowDidMiniaturizeNotification", "windowDidMiniaturize:"),
        sdl::EVENT_WINDOW_RESTORED => window_notify(window, "NSWindowDidDeminiaturizeNotification", "windowDidDeminiaturize:"),
        sdl::EVENT_WINDOW_FOCUS_GAINED => {
            set_active(true);
            let st = w(window);
            if st.first_responder == window && st.content != 0 && msg0(st.content, sel("acceptsFirstResponder")) & 0xFF != 0 {
                win_make_first_responder(window, 0, st.content);
            }
            become_key(window);
        }
        sdl::EVENT_WINDOW_FOCUS_LOST => {
            if app().key_window == window {
                app().key_window = 0;
                window_notify(window, "NSWindowDidResignKeyNotification", "windowDidResignKey:");
            }
            // The program stays active when the keyboard only went to another of its windows.
            if unsafe { sdl::SDL_GetKeyboardFocus() }.is_null() {
                set_active(false);
            }
        }
        sdl::EVENT_WINDOW_CLOSE_REQUESTED => {
            let delegate = w(window).delegate;
            if delegate == 0 || !responds(isa(delegate), sel("windowShouldClose:")) || msg1(delegate, sel("windowShouldClose:"), window) & 0xFF != 0 {
                msg0(window, sel("close"));
            }
        }
        _ => return false,
    }
    true
}

// ---- setup ----------------------------------------------------------------------------------

extern "C" fn nothing(_this: Id, _: Sel) {}
extern "C" fn name_of_class(this: Id, _: Sel) -> Id {
    s(&class_name(isa(this)))
}
extern "C" fn workspace_center(_this: Id, _: Sel) -> Id {
    msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter"))
}
extern "C" fn nil(_this: Id, _: Sel) -> Id {
    0
}
extern "C" fn yes(_this: Id, _: Sel) -> bool {
    true
}
pub fn override_methods(class: &str, methods: &[(&str, usize)], class_methods: &[(&str, usize)]) {
    let cls = class_named(class).unwrap();
    add_methods(cls, methods.iter().map(|&(n, f)| (sel(n), f)));
    add_methods(unsafe { (*cls).isa }, class_methods.iter().map(|&(n, f)| (sel(n), f)));
}
/// The same for properties that hold an object.
pub fn plain_objects(class: &str, names: &[&str]) {
    let cls = class_named(class).unwrap();
    for n in names {
        let setter = format!("set{}{}:", n[..1].to_uppercase(), &n[1..]);
        add_methods(cls, [(sel(n), get as *const () as usize), (sel(&setter), set_object as *const () as usize)]);
    }
}
/// Every property of a list as a plain value: getter and setter.
pub fn plain(class: &str, names: &[&str]) {
    let cls = class_named(class).unwrap();
    for n in names {
        let setter = format!("set{}{}:", n[..1].to_uppercase(), &n[1..]);
        let is = format!("is{}{}", n[..1].to_uppercase(), &n[1..]);
        add_methods(cls, [(sel(n), get as *const () as usize), (sel(&is), get as *const () as usize), (sel(&setter), set as *const () as usize)]);
    }
}

pub fn define() {
    menubar::define();
    panels::define();
    pasteboard::define();
    plain_objects("NSControl", &["title", "stringValue", "keyEquivalent"]);
    plain("NSControl", &["target", "action", "tag", "enabled", "state"]);
    // ponytail: nobody is told of a changed property yet; Qt only watches for the desktop's theme this way
    override_methods("NSObject", m! { "addObserver:forKeyPath:options:context:" => nothing, "removeObserver:forKeyPath:" => nothing,
        "removeObserver:forKeyPath:context:" => nothing, "className" => name_of_class }, &[]);
    override_methods("NSApplication", m! {
        "run" => app_run, "stop:" => app_stop, "isRunning" => app_is_running, "sendEvent:" => app_send_event,
        "nextEventMatchingMask:untilDate:inMode:dequeue:" => app_next_event, "postEvent:atStart:" => app_post_event,
        "beginModalSessionForWindow:" => modal_begin, "runModalSession:" => modal_run, "endModalSession:" => modal_end,
        "runModalForWindow:" => modal_for_window, "stopModal" => modal_stop, "stopModalWithCode:" => modal_stop, "abortModal" => modal_stop,
        "menu" => get, "setMenu:" => set_object, "dockTile" => nil, "isFullKeyboardAccessEnabled" => yes, "modalWindow" => modal_window, "orderedWindows" => app_ordered_windows, "windowWithWindowNumber:" => app_window_numbered,
    }, &[]);
    override_methods("NSEvent", m! { "copyWithZone:" => itself, "subtype" => get, "data1" => get, "data2" => get }, m! {
        "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:" => ev_other, "mouseLocation" => mouse_location,
        "enterExitEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:trackingNumber:userData:" => ev_enter_exit,
        "addGlobalMonitorForEventsMatchingMask:handler:" => global_monitor,
    });
    override_methods("NSScreen", m! { "backingScaleFactor" => backing_scale }, &[]);
    override_methods("NSWindow", m! {
        "cursorUpdate:" => win_cursor_update,
        "initWithContentRect:styleMask:backing:defer:" => win_init, "initWithContentRect:styleMask:backing:defer:screen:" => win_init_screen,
        "orderFront:" => win_order_front, "orderFrontRegardless" => win_order_front, "orderBack:" => win_order_front,
        "makeKeyAndOrderFront:" => win_make_key_and_order_front, "orderOut:" => win_order_out, "orderWindow:relativeTo:" => win_order_window,
        "setContentView:" => win_set_content, "isSheet" => nil, "occlusionState" => win_occlusion, "setFrame:display:" => win_set_frame, "setFrame:display:animate:" => win_set_frame_animate,
        "setFrameOrigin:" => win_set_frame_origin, "setFrameTopLeftPoint:" => win_set_frame_top_left, "setContentSize:" => win_set_content_size,
        "setContentMinSize:" => win_set_min_size, "setMinSize:" => win_set_min_size, "setTitle:" => win_set_title, "setStyleMask:" => win_set_style,
        "setViewsNeedDisplay:" => win_views_need_display, "setTitleWithRepresentedFilename:" => win_set_title_file, "toolbar" => nil,
        "alphaValue" => win_alpha, "setAlphaValue:" => win_set_alpha, "isZoomed" => win_flag, "isMiniaturized" => win_flag, "zoom:" => win_zoom,
        "performZoom:" => win_zoom, "miniaturize:" => win_miniaturize, "deminiaturize:" => win_deminiaturize, "close" => win_close,
        "convertRectToScreen:" => win_to_screen, "convertRectFromScreen:" => win_from_screen, "convertPointToScreen:" => win_point_to_screen,
        "convertPointFromScreen:" => win_point_from_screen, "mouseLocationOutsideOfEventStream" => win_mouse_location,
        "backingScaleFactor" => backing_scale, "sendEvent:" => win_send, "canBecomeKeyWindow" => yes, "canBecomeMainWindow" => yes,
        "colorSpace" => nil, "setColorSpace:" => win_ignore1, "setContentMaxSize:" => nothing, "setContentResizeIncrements:" => nothing, "setResizeIncrements:" => nothing,
    }, m! { "windowNumberAtPoint:belowWindowWithWindowNumber:" => win_number_at });
    plain("NSWindow", &["level", "opaque", "hasShadow", "ignoresMouseEvents", "collectionBehavior", "hidesOnDeactivate", "animationBehavior", "tabbingMode",
        "restorable", "documentEdited", "titlebarAppearsTransparent", "titleVisibility", "releasedWhenClosed", "movableByWindowBackground", "worksWhenModal"]);
    let window = class_named("NSWindow").unwrap();
    define_class("NSPanel", Some(window), 8, m! { "isFloatingPanel" => get, "setFloatingPanel:" => set, "setBecomesKeyOnlyIfNeeded:" => set, "becomesKeyOnlyIfNeeded" => get }, &[]);
    override_methods("NSView", m! {
        "convertPoint:fromView:" => view_point_from, "convertPoint:toView:" => view_point_to, "convertRect:fromView:" => view_rect_from,
        "convertRect:toView:" => view_rect_to, "hitTest:" => view_hit, "setFrameOrigin:" => view_set_origin, "setFrameSize:" => view_set_size,
        "setHidden:" => view_set_hidden, "isHiddenOrHasHiddenAncestor" => view_hidden_here, "visibleRect" => view_bounds_of,
        "addSubview:" => view_add, "removeFromSuperview" => view_remove, "addSubview:positioned:relativeTo:" => view_add_positioned, "makeBackingLayer" => view_make_layer, "setWantsLayer:" => view_set_wants_layer,
        "setLayer:" => view_set_layer, "setNeedsDisplay:" => view_set_needs_display, "setNeedsDisplayInRect:" => view_set_needs_display_in,
        "needsDisplay" => view_needs_display, "display" => view_display, "displayIfNeeded" => view_display, "viewWillMoveToSuperview:" => win_ignore1,
        "viewDidMoveToSuperview" => nothing, "viewWillMoveToWindow:" => win_ignore1, "viewDidChangeBackingProperties" => nothing, "viewDidHide" => nothing,
        "viewDidUnhide" => nothing, "inLiveResize" => nil, "unregisterDraggedTypes" => nothing,
        "inputContext" => nil, "menuForEvent:" => win_nil1, "performKeyEquivalent:" => win_nil1, "canDrawConcurrently" => nil,
    }, &[]);
    override_methods("NSWorkspace", m! { "iconForFileType:" => win_nil1, "iconForFile:" => win_nil1, "notificationCenter" => workspace_center }, &[]);
    plain("NSView", &["postsFrameChangedNotifications", "focusRingType", "layerContentsRedrawPolicy", "layerContentsPlacement", "toolTip"]);
    override_methods("CALayer", m! {
        "contents" => layer_contents, "setContents:" => layer_set_contents, "contentsScale" => layer_scale, "setContentsScale:" => layer_set_scale,
        "setNeedsDisplay" => layer_needs_display, "delegate" => get, "setDelegate:" => set, "mask" => get, "setMask:" => layer_set_mask,
    }, &[]);
    define_class("CAShapeLayer", class_named("CALayer"), 8, m! { "path" => get, "setPath:" => set_object }, &[]);
    let cls = unsafe { (*class_named("NSCursor").unwrap()).isa };
    add_methods(cls, POINTERS.iter().map(|&(name, _)| (sel(&format!("{name}Cursor")), named_cursor as *const () as usize)));
}
/// Events never change, so a copy is the same one.
extern "C" fn itself(this: Id, _: Sel, _zone: usize) -> Id {
    retain(this)
}
const POINTERS: [(&str, u32); 19] = [("arrow", 0), ("IBeam", 1), ("crosshair", 3), ("resizeLeft", 7), ("resizeRight", 7), ("resizeLeftRight", 7), ("resizeUp", 8),
    ("resizeDown", 8), ("resizeUpDown", 8), ("closedHand", 9), ("openHand", 9), ("operationNotAllowed", 10), ("pointingHand", 11), ("dragCopy", 11), ("dragLink", 11),
    ("contextualMenu", 0), ("_windowResizeNorthWestSouthEast", 5), ("_windowResizeNorthEastSouthWest", 6), ("disappearingItem", 0)];
/// Made when first asked for: before SDL has started it makes none, and showing none leaves the last pointer as it is, an empty one too.
extern "C" fn named_cursor(_cls: Id, cmd: Sel) -> Id {
    static MADE: std::sync::OnceLock<HashMap<Sel, Id>> = std::sync::OnceLock::new();
    let made = MADE.get_or_init(|| {
        sdl_init();
        POINTERS.iter().map(|&(name, shape)| (sel(&format!("{name}Cursor")), image::system_cursor(shape))).collect()
    });
    made.get(&cmd).copied().unwrap_or(0)
}
/// Nobody on the way up from the view under the pointer has a pointer of its own.
extern "C" fn win_cursor_update(_this: Id, _: Sel, _event: Id) {
    msg0(named_cursor(0, sel("arrowCursor")), sel("set"));
}
/// Events of other programs: the desktop shows them to nobody.
extern "C" fn global_monitor(_cls: Id, _: Sel, _mask: u64, _block: Id) -> Id {
    autorelease(new_of("NSObject"))
}

/// CGAffineTransform: x' = a·x + c·y + tx, y' = b·x + d·y + ty.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}
static IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };
extern "C" fn affine_make(a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) -> Affine {
    Affine { a, b, c, d, tx, ty }
}
extern "C" fn affine_scaling(x: f64, y: f64) -> Affine {
    Affine { a: x, d: y, ..IDENTITY }
}
extern "C" fn affine_translation(tx: f64, ty: f64) -> Affine {
    Affine { tx, ty, ..IDENTITY }
}
/// First `t`, then `u`.
extern "C" fn affine_concat(t: Affine, u: Affine) -> Affine {
    let at = affine_point(Point { x: t.tx, y: t.ty }, u);
    Affine { a: t.a * u.a + t.b * u.c, b: t.a * u.b + t.b * u.d, c: t.c * u.a + t.d * u.c, d: t.c * u.b + t.d * u.d, tx: at.x, ty: at.y }
}
extern "C" fn affine_scale(t: Affine, x: f64, y: f64) -> Affine {
    affine_concat(affine_scaling(x, y), t)
}
extern "C" fn affine_translate(t: Affine, x: f64, y: f64) -> Affine {
    affine_concat(affine_translation(x, y), t)
}
extern "C" fn affine_invert(t: Affine) -> Affine {
    let det = t.a * t.d - t.b * t.c;
    if det == 0.0 {
        return t;
    }
    let i = Affine { a: t.d / det, b: -t.b / det, c: -t.c / det, d: t.a / det, tx: 0.0, ty: 0.0 };
    let at = affine_point(Point { x: -t.tx, y: -t.ty }, i);
    Affine { tx: at.x, ty: at.y, ..i }
}
extern "C" fn affine_point(p: Point, t: Affine) -> Point {
    Point { x: t.a * p.x + t.c * p.y + t.tx, y: t.b * p.x + t.d * p.y + t.ty }
}
extern "C" fn affine_rect(r: Rect, t: Affine) -> Rect {
    let (x, y, right, top) = (r.origin.x, r.origin.y, r.origin.x + r.size.w, r.origin.y + r.size.h);
    let p = [(x, y), (right, y), (x, top), (right, top)].map(|(x, y)| affine_point(Point { x, y }, t));
    let (low, high) = p.iter().fold((p[0], p[0]), |(l, h), p| (Point { x: l.x.min(p.x), y: l.y.min(p.y) }, Point { x: h.x.max(p.x), y: h.y.max(p.y) }));
    corners(low, high)
}
extern "C" fn same_rect(a: Rect, b: Rect) -> bool {
    a == b
}
extern "C" fn empty_rect(r: Rect) -> bool {
    r.size.w <= 0.0 || r.size.h <= 0.0
}
extern "C" fn union_rect(a: Rect, b: Rect) -> Rect {
    if empty_rect(a) || empty_rect(b) {
        return if empty_rect(a) { b } else { a };
    }
    let (x, y) = (a.origin.x.min(b.origin.x), a.origin.y.min(b.origin.y));
    let (right, top) = ((a.origin.x + a.size.w).max(b.origin.x + b.size.w), (a.origin.y + a.size.h).max(b.origin.y + b.size.h));
    Rect::new(x, y, right - x, top - y)
}
extern "C" fn mouse_in_rect(p: Point, r: Rect, _flipped: bool) -> bool {
    view_mouse_in_rect(0, 0, p, r)
}
/// NSFileTypeForHFSTypeCode('APPL') is the text "'APPL'".
extern "C" fn file_type_of_code(code: u32) -> Id {
    s(&format!("'{}'", String::from_utf8_lossy(&code.to_be_bytes())))
}
/// 24 bits of RGB.
extern "C" fn best_depth() -> i32 {
    0x208
}
extern "C" fn depth_color_space(_depth: i32) -> Id {
    s("NSCalibratedRGBColorSpace")
}
extern "C" fn same(x: Id) -> Id {
    x
}
extern "C" fn alone(x: Id) -> Id {
    autorelease(array(vec![x]))
}
static WEIGHTS: [(&str, f64); 9] = [("_NSFontWeightUltraLight", -0.8), ("_NSFontWeightThin", -0.6), ("_NSFontWeightLight", -0.4), ("_NSFontWeightRegular", 0.0),
    ("_NSFontWeightMedium", 0.23), ("_NSFontWeightSemibold", 0.3), ("_NSFontWeightBold", 0.4), ("_NSFontWeightHeavy", 0.56), ("_NSFontWeightBlack", 0.62)];

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "_CGAffineTransformMake" => affine_make, "_CGAffineTransformMakeScale" => affine_scaling, "_CGAffineTransformMakeTranslation" => affine_translation,
        "_CGAffineTransformConcat" => affine_concat, "_CGAffineTransformScale" => affine_scale, "_CGAffineTransformTranslate" => affine_translate,
        "_CGAffineTransformInvert" => affine_invert, "_CGPointApplyAffineTransform" => affine_point, "_CGRectApplyAffineTransform" => affine_rect,
        "_CGPathCreateMutable" => path_new, "_CGPathAddRect" => path_add_rect, "_CGPathRelease" => release, "_CGPathRetain" => retain,
        "_NSEqualRects" => same_rect, "_NSIsEmptyRect" => empty_rect, "_NSUnionRect" => union_rect, "_NSMouseInRect" => mouse_in_rect,
        "_NSFileTypeForHFSTypeCode" => file_type_of_code, "_NSBestDepth" => best_depth, "_NSColorSpaceFromDepth" => depth_color_space, "_NSBeep" => done,
        "_NSAccessibilityPostNotification" => done, "_NSAccessibilityPostNotificationWithUserInfo" => done, "_NSAccessibilityRoleDescription" => same,
        "_NSAccessibilityActionDescription" => same, "_NSAccessibilityUnignoredAncestor" => same, "_NSAccessibilityUnignoredChildren" => same,
        "_NSAccessibilityUnignoredChildrenForOnlyChild" => alone,
        "_IOSurfaceCreate" => surface_create, "_IOSurfaceGetBaseAddress" => surface_base, "_IOSurfaceGetBytesPerRow" => surface_row,
        "_IOSurfaceGetWidth" => surface_wide, "_IOSurfaceGetHeight" => surface_high, "_IOSurfaceIsInUse" => surface_in_use,
        "_IOSurfaceAlignProperty" => surface_align, "_IOSurfaceGetPropertyMaximum" => surface_maximum, "_IOSurfaceLock" => done,
        "_IOSurfaceUnlock" => done, "_IOSurfaceSetValue" => done, "_IOSurfaceRemoveValue" => done,
        "_CVDisplayLinkCreateWithCGDisplay" => link_create, "_CVDisplayLinkSetOutputCallback" => link_callback, "_CVDisplayLinkStart" => link_start,
        "_CVDisplayLinkStop" => link_stop, "_CVDisplayLinkIsRunning" => link_running, "_CVDisplayLinkRelease" => link_release,
    };
    t.push(("_CGAffineTransformIdentity", &IDENTITY as *const Affine as usize));
    t.extend(WEIGHTS.iter().map(|w| (w.0, &w.1 as *const f64 as usize)));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn flips(_: Id, _: Sel) -> bool {
        true
    }
    fn view(class: &str, parent: Id, frame: Rect) -> Id {
        let new = view_init_frame(new_of(class), 0, frame);
        if parent != 0 {
            view_add_subview(parent, 0, new);
        }
        new
    }

    /// A flipped content view (as Qt's are) with a flipped child and a plain one inside that.
    #[test]
    fn flipped_views() {
        crate::objc::symbols();
        crate::appkit::symbols();
        define_class("FlippedView", class_named("NSView"), 8, m! { "isFlipped" => flips }, &[]);
        let content = view("FlippedView", 0, Rect::new(0.0, 0.0, 200.0, 100.0));
        let child = view("FlippedView", content, Rect::new(10.0, 20.0, 50.0, 30.0));
        let plain = view("NSView", child, Rect::new(5.0, 5.0, 10.0, 10.0));
        // 20 below the top of a window 100 high, 30 high itself: its bottom is at 50.
        assert_eq!(place(child), Rect::new(10.0, 50.0, 50.0, 30.0));
        assert_eq!(from_window(child, Point { x: 10.0, y: 80.0 }), Point { x: 0.0, y: 0.0 });
        assert_eq!(place(plain), Rect::new(15.0, 65.0, 10.0, 10.0));
        assert_eq!(view_point_to(plain, 0, Point { x: 1.0, y: 2.0 }, 0), Point { x: 16.0, y: 67.0 });
        assert_eq!(view_point_from(plain, 0, Point { x: 16.0, y: 67.0 }, 0), Point { x: 1.0, y: 2.0 });
        assert_eq!(view_rect_to(child, 0, Rect::new(0.0, 0.0, 5.0, 10.0), 0), Rect::new(10.0, 70.0, 5.0, 10.0));
        assert_eq!(grown(Rect::new(5.0, 50.0, 10.0, 20.0), Size { w: 30.0, h: 40.0 }), Rect::new(5.0, 30.0, 30.0, 40.0));
    }
    #[test]
    fn only_changes_are_painted() {
        let picture = |marks: &[usize]| {
            let mut bytes = vec![0u128; 10];
            marks.iter().for_each(|&y| bytes[y] = 1);
            Surface { wide: 4, high: 10, row: 16, bytes, uses: 0 }
        };
        assert_eq!(changed_rows(&picture(&[]), &picture(&[3, 5])), Some(3..6));
        assert!(changed_rows(&picture(&[4]), &picture(&[4])).unwrap().is_empty());
        let r = |x, y, w, h| sdl::Rect { x, y, w, h };
        assert!(covers(&r(0, 0, 10, 10), &overlap(&r(5, 5, 20, 20), &r(0, 0, 10, 10))));
        assert!(!covers(&r(0, 0, 10, 10), &r(5, 5, 6, 5)));
    }
    /// Left for the view around it, an inner view no longer chooses the pointer.
    #[test]
    fn who_picks_the_pointer() {
        crate::objc::symbols();
        crate::appkit::symbols();
        let tracked = |parent, size: f64| {
            let view = view("NSView", parent, Rect::new(0.0, 0.0, size, size));
            let area = create_instance(class_named("NSTrackingArea").unwrap());
            set_state(area, Tracking { rect: Rect::default(), options: 0x200 | CURSOR_UPDATE, owner: view, info: 0, inside: false });
            v(view).tracking.push(area);
            view
        };
        let outer = tracked(0, 100.0);
        let inner = tracked(outer, 40.0);
        let owner = |x: f64| picks_pointer(outer, Point { x, y: 20.0 }).map(|a| a.1);
        assert_eq!((owner(20.0), owner(60.0), owner(120.0)), (Some(inner), Some(outer), None));
        v(inner).hidden = true;
        assert_eq!(owner(20.0), Some(outer));
    }
    #[test]
    fn shapes() {
        crate::objc::symbols();
        crate::appkit::symbols();
        let path = path_new();
        path_add_rect(path, std::ptr::null(), Rect::new(0.0, 0.0, 281.0, 4.0));
        path_add_rect(path, &affine_translation(10.0, 0.0), Rect::new(0.0, 4.0, 4.0, 790.0));
        assert_eq!(state::<Path>(path).unwrap().0, [Rect::new(0.0, 0.0, 281.0, 4.0), Rect::new(10.0, 4.0, 4.0, 790.0)]);
        let r = scaled(Rect::new(0.5, 1.0, 3.0, 2.5), 1.5);
        assert_eq!((r.x, r.y, r.w, r.h), (1, 2, 4, 3));
        release(path);
        // What a plain layer is told leaves a Metal layer's own state alone.
        let plain = msg0(class_named("CALayer").unwrap() as Id, sel("new"));
        set_state(plain, 5u8);
        layer_needs_display(plain, sel("setNeedsDisplay"));
        layer_set_mask(plain, sel("setMask:"), 0);
        assert_eq!(state::<u8>(plain), Some(&mut 5));
    }
    #[test]
    fn transforms() {
        let t = affine_translate(affine_scaling(2.0, 3.0), 10.0, 20.0);
        assert_eq!(affine_point(Point { x: 1.0, y: 1.0 }, t), Point { x: 22.0, y: 63.0 });
        assert_eq!(affine_concat(t, affine_invert(t)), IDENTITY);
        assert_eq!(affine_rect(Rect::new(1.0, 2.0, 3.0, 4.0), affine_scaling(-1.0, 2.0)), Rect::new(-4.0, 4.0, 3.0, 8.0));
    }
    #[test]
    fn queue_joins_moves() {
        crate::objc::symbols();
        crate::appkit::symbols();
        let event = |kind, x| {
            let e = ev_other(0, 0, kind, Point { x, y: 0.0 }, 0, 0.0, 0, 0, 0, 0, 0);
            event_state(e).unwrap().delta.x = 1.0;
            e
        };
        for (kind, x) in [(5, 1.0), (5, 2.0), (1, 2.0), (5, 3.0)] {
            post(event(kind, x));
        }
        assert_eq!(ev(queued(1 << 1, false)).kind, 1);
        let first = ev(queued(u64::MAX, true)).clone();
        assert_eq!((first.kind, first.location.x, first.delta.x), (5, 2.0, 2.0));
        assert_eq!(ev(queued(u64::MAX, true)).kind, 1);
        assert_eq!(ev(queued(u64::MAX, true)).location.x, 3.0);
        assert_eq!(queued(u64::MAX, true), 0);
    }
}

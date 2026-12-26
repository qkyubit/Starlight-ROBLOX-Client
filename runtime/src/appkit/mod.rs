//! AppKit on SDL3: NSApplication and its run loop, nib loading, windows and views (one SDL
//! window per NSWindow), screens, and events translated from SDL. Coordinates follow AppKit:
//! points, origin at the bottom left.

pub mod cfsocket;
pub mod controls;
pub mod desk;
pub mod fonts;
pub mod gamepad;
pub mod gl;
pub mod image;
pub mod menubar;
pub mod panels;
pub mod pasteboard;
pub mod qt;
pub mod runloop;
#[allow(dead_code)] // the FFI surface is wider than what is used today
pub mod sdl;
pub mod textview;
pub mod webpanel;
pub mod webview;

use crate::objc::collections::{Num, array, dict, items, number};
use crate::objc::foundation::{nsstring, string};
use crate::objc::*;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.origin.x && p.y >= self.origin.y && p.x < self.origin.x + self.size.w && p.y < self.origin.y + self.size.h
    }
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { origin: Point { x, y }, size: Size { w, h } }
    }
}

/// Parses "{{x, y}, {w, h}}" or "{w, h}" (nib geometry strings).
pub fn parse_numbers(s: &str) -> Vec<f64> {
    s.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == 'e')).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).collect()
}

fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap())
}

static DESKTOP: AtomicBool = AtomicBool::new(false);
/// Whether a desktop program runs here (Roblox Studio, see `desk`) and not the player.
pub fn desktop() -> bool {
    DESKTOP.load(Relaxed)
}
/// Called before the program is loaded: the classes are made for it.
pub fn be_desktop() {
    DESKTOP.store(true, Relaxed);
    // Qt draws text with its own FreeType, so CoreText only has to say which fonts there are.
    unsafe { std::env::set_var("QT_QPA_PLATFORM", "cocoa:fontengine=freetype") };
}
fn s(text: &str) -> Id {
    autorelease(nsstring(text))
}

// ---- NSApplication --------------------------------------------------------------------------

pub static NSAPP: AtomicUsize = AtomicUsize::new(0);
static LAUNCHED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// What to open after launch: a roblox-player: / roblox:// URL (a kAEGetURL Apple event) or a file's path.
pub static PENDING_URL: Mutex<Option<String>> = Mutex::new(None);

#[derive(Default)]
struct App {
    delegate: Id,
    main_menu: Id,
    windows: Vec<Id>,
    key_window: Id,
    current_event: Id,
}
fn app() -> &'static mut App {
    let a = NSAPP.load(Acquire);
    state::<App>(a).expect("NSApp not created")
}

fn shared_application() -> Id {
    let a = NSAPP.load(Acquire);
    if a != 0 {
        return a;
    }
    sdl_init();
    let obj = new_of("NSApplication");
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    set_state(obj, App::default());
    NSAPP.store(obj, Release);
    obj
}

fn sdl_init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        // The launcher's starlight-roblox.desktop: desktops without window icons (GNOME) take name and icon from there.
        sdl::SDL_SetHint(c"SDL_APP_ID".as_ptr(), if desktop() { c"starlight-studio" } else { c"starlight-roblox" }.as_ptr());
        sdl::SDL_SetHint(c"SDL_VIDEO_DRIVER".as_ptr(), c"wayland,x11".as_ptr());
        // macOS keeps showing a locked pointer: the shift lock crosshair is one.
        sdl::SDL_SetHint(c"SDL_MOUSE_RELATIVE_CURSOR_VISIBLE".as_ptr(), c"1".as_ptr());
        if desktop() {
            sdl::SDL_SetHint(c"SDL_QUIT_ON_LAST_WINDOW_CLOSE".as_ptr(), c"0".as_ptr()); // the program decides
            sdl::SDL_SetHint(c"SDL_MOUSE_FOCUS_CLICKTHROUGH".as_ptr(), c"1".as_ptr()); // Qt's views take the click that activates their window
        }
        if !sdl::SDL_Init(sdl::INIT_VIDEO | sdl::INIT_GAMEPAD) {
            eprintln!("starlight-rt: SDL_Init: {}", sdl::error());
        }
        if desktop() && !crate::metal::child::wayland() {
            // X11: with the GPU, SDL would remake each window at its first picture, and a 3D view's window goes with the old one.
            sdl::SDL_SetHint(c"SDL_FRAMEBUFFER_ACCELERATION".as_ptr(), c"0".as_ptr());
        }
    });
}

/// Posts `name` with NSApp as the object and calls the matching delegate method.
fn notify_delegate(name: &str, method: Sel) {
    let note = msg_n(class_named("NSNotification").unwrap() as Id, sel("notificationWithName:object:userInfo:"), &[s(name), NSAPP.load(Acquire), 0]);
    let center = msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter"));
    msg1(center, sel("postNotification:"), note);
    let delegate = app().delegate;
    if delegate != 0 && responds(isa(delegate), method) {
        msg1(delegate, method, note);
    }
}

/// objc_msgSend with up to four object arguments.
pub fn msg_n(obj: Id, sel: Sel, args: &[usize]) -> Id {
    let f: extern "C" fn(Id, Sel, usize, usize, usize, usize) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    let a = |i: usize| args.get(i).copied().unwrap_or(0);
    f(obj, sel, a(0), a(1), a(2), a(3))
}

extern "C" fn app_shared(_cls: Id, _: Sel) -> Id {
    shared_application()
}
extern "C" fn app_delegate(_this: Id, _: Sel) -> Id {
    app().delegate
}
extern "C" fn app_set_delegate(_this: Id, _: Sel, d: Id) {
    app().delegate = d;
}
extern "C" fn app_main_menu(_this: Id, _: Sel) -> Id {
    app().main_menu
}
extern "C" fn app_set_main_menu(_this: Id, _: Sel, m: Id) {
    app().main_menu = retain(m);
}
extern "C" fn app_windows(_this: Id, _: Sel) -> Id {
    autorelease(array(app().windows.clone()))
}
extern "C" fn app_key_window(_this: Id, _: Sel) -> Id {
    app().key_window
}
extern "C" fn app_current_event(_this: Id, _: Sel) -> Id {
    app().current_event
}
extern "C" fn app_yes(_this: Id, _: Sel) -> bool {
    true
}
extern "C" fn app_ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn app_zero(_this: Id, _: Sel) -> usize {
    0
}
extern "C" fn app_is_running(_this: Id, _: Sel) -> bool {
    RUNNING.load(Relaxed)
}
extern "C" fn app_finish_launching(_this: Id, _: Sel) {
    if LAUNCHED.swap(true, AcqRel) {
        return;
    }
    notify_delegate("NSApplicationWillFinishLaunchingNotification", sel("applicationWillFinishLaunching:"));
    if let Some(url) = PENDING_URL.lock().unwrap().take() {
        deliver_url(&url);
    }
    notify_delegate("NSApplicationDidFinishLaunchingNotification", sel("applicationDidFinishLaunching:"));
    set_active(true); // AppKit activates a launched app right after didFinishLaunching
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// App activation, as AppKit reports it: will/did become (resign) active notifications to
/// observers and the delegate. Roblox throttles rendering while it believes it is inactive.
fn set_active(active: bool) {
    if ACTIVE.swap(active, AcqRel) == active {
        return;
    }
    if active {
        notify_delegate("NSApplicationWillBecomeActiveNotification", sel("applicationWillBecomeActive:"));
        notify_delegate("NSApplicationDidBecomeActiveNotification", sel("applicationDidBecomeActive:"));
    } else {
        notify_delegate("NSApplicationWillResignActiveNotification", sel("applicationWillResignActive:"));
        notify_delegate("NSApplicationDidResignActiveNotification", sel("applicationDidResignActive:"));
    }
}
extern "C" fn app_is_active(_this: Id, _: Sel) -> bool {
    ACTIVE.load(Acquire)
}
extern "C" fn app_run(this: Id, _: Sel) {
    msg0(this, sel("finishLaunching"));
    RUNNING.store(true, Release);
    while RUNNING.load(Acquire) {
        let pool = pool_push();
        runloop::run_main_once(0.25);
        pool_pop(pool);
    }
}
extern "C" fn app_stop(_this: Id, _: Sel, _sender: Id) {
    RUNNING.store(false, Release);
    runloop::wake_main();
}
extern "C" fn app_terminate(this: Id, _: Sel, _sender: Id) {
    let delegate = app().delegate;
    const NOW: usize = 1;
    if desktop() && delegate != 0 && responds(isa(delegate), sel("applicationShouldTerminate:"))
        && msg1(delegate, sel("applicationShouldTerminate:"), this) as u32 as usize != NOW
    {
        return; // it asks about unsaved work first, or leaves by itself
    }
    if delegate != 0 && responds(isa(delegate), sel("applicationWillTerminate:")) {
        notify_delegate("NSApplicationWillTerminateNotification", sel("applicationWillTerminate:"));
    }
    std::process::exit(0);
}
extern "C" fn app_send_event(_this: Id, _: Sel, event: Id) {
    let window = event_state(event).map_or(0, |e| e.window);
    if window != 0 {
        msg1(window, sel("sendEvent:"), event);
    }
}

/// Delivers a URL the way a browser launch reaches a Mac app: the delegate's
/// application:openURLs: (0.750 and macOS 10.13+), else a kAEGetURL Apple event handler (0.588, Qt). A path comes as
/// from the Finder.
pub fn deliver_url(url: &str) {
    let delegate = app().delegate;
    if url.starts_with('/') {
        if delegate != 0 && responds(isa(delegate), sel("application:openFiles:")) {
            let files = autorelease(crate::objc::collections::array(vec![s(url)]));
            msg_n(delegate, sel("application:openFiles:"), &[shared_application(), files]);
        }
        return;
    }
    if delegate != 0 && responds(isa(delegate), sel("application:openURLs:")) {
        let ns_url = msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(url));
        let urls = autorelease(crate::objc::collections::array(vec![ns_url]));
        msg_n(delegate, sel("application:openURLs:"), &[shared_application(), urls]);
        return;
    }
    const GURL: u32 = u32::from_be_bytes(*b"GURL");
    let handler = crate::objc::system::EVENT_HANDLERS.lock().unwrap().iter().find(|h| h.0 == GURL && h.1 == GURL).map(|h| (h.2, h.3));
    let Some((target, selector)) = handler else {
        eprintln!("starlight-rt: no kAEGetURL handler registered; dropping {url}");
        return;
    };
    let event = new_of("NSAppleEventDescriptor");
    set_state(event, Descriptor(url.to_owned()));
    msg_n(target, selector, &[event, 0]);
    release(event);
}
struct Descriptor(String);
extern "C" fn desc_param(this: Id, _: Sel, _keyword: u32) -> Id {
    this
}
extern "C" fn desc_string(this: Id, _: Sel) -> Id {
    s(&state::<Descriptor>(this).map_or(String::new(), |d| d.0.clone()))
}

// ---- NSApplicationMain and nib loading ------------------------------------------------------

extern "C" fn ns_application_main(_argc: i32, _argv: usize) -> i32 {
    let app_obj = shared_application();
    let bundle = crate::objc::system::main_bundle();
    let nib_name = string(msg1(bundle, sel("objectForInfoDictionaryKey:"), s("NSMainNibFile")));
    if !nib_name.is_empty() {
        let path = msg_n(bundle, sel("pathForResource:ofType:"), &[s(&nib_name), s("nib")]);
        if path != 0 {
            load_nib(&string(path), app_obj);
        }
    }
    msg0(app_obj, sel("run"));
    0
}

/// Loads a compiled nib (NSKeyedArchiver plist): instantiates its objects, connects outlets,
/// sends -awakeFromNib, shows the windows marked visible.
fn load_nib(path: &str, owner: Id) {
    let file = if std::path::Path::new(path).is_dir() { format!("{path}/keyedobjects.nib") } else { path.to_owned() };
    let Some(archive) = std::fs::read(&file).ok().and_then(|b| crate::objc::system::parse_plist(&b)) else {
        eprintln!("starlight-rt: cannot read nib {file}");
        return;
    };
    let mut nib = Nib { objects: items(get(archive, "$objects")).clone(), made: HashMap::new(), owner, awake: Vec::new() };
    let Some(data) = uid(get(get(archive, "$top"), "IB.objectdata")) else { return };
    let data = nib.objects[data];
    let connections = uid(get(data, "NSConnections")).map(|c| nib.list(c)).unwrap_or_default();
    for c in connections {
        let conn = nib.objects[c];
        if nib.class_of(conn) != "NSNibOutletConnector" {
            continue;
        }
        let (Some(src), Some(dst)) = (uid(get(conn, "NSSource")), uid(get(conn, "NSDestination"))) else { continue };
        let label = string(nib.value(get(conn, "NSLabel")));
        let (src, dst) = (nib.make(src), nib.make(dst));
        set_outlet(src, &label, dst);
    }
    for obj in nib.awake.clone() {
        if responds(isa(obj), sel("awakeFromNib")) {
            msg0(obj, sel("awakeFromNib"));
        }
    }
    if let Some(visible) = uid(get(data, "NSVisibleWindows")) {
        for w in nib.list(visible) {
            let window = nib.make(w);
            msg1(window, sel("makeKeyAndOrderFront:"), 0);
        }
    }
}

fn get(d: Id, key: &str) -> Id {
    let k = nsstring(key);
    let v = dict(d).and_then(|d| d.get(k)).unwrap_or(0);
    release(k);
    v
}
fn uid(v: Id) -> Option<usize> {
    let n = get(v, "CF$UID");
    (n != 0).then(|| msg0(n, sel("integerValue")))
}

struct Nib {
    objects: Vec<Id>,
    made: HashMap<usize, Id>,
    owner: Id,
    awake: Vec<Id>,
}

impl Nib {
    fn value(&self, v: Id) -> Id {
        match uid(v) {
            Some(i) => self.objects[i],
            None => v,
        }
    }
    fn class_of(&self, o: Id) -> String {
        uid(get(o, "$class")).map_or(String::new(), |c| string(get(self.objects[c], "$classname")))
    }
    fn list(&self, i: usize) -> Vec<usize> {
        let o = self.objects[i];
        items(get(o, "NS.objects")).iter().filter_map(|&u| uid(u)).collect()
    }
    fn instance(&mut self, class: &str, init: impl FnOnce(Id) -> Id) -> Id {
        let cls = class_named(class).unwrap_or_else(|| {
            eprintln!("starlight-rt: nib class {class} missing, using NSObject");
            class_named("NSObject").unwrap()
        });
        let obj = init(msg0(cls as Id, sel("alloc")));
        if !class_name(cls).starts_with("NS") {
            self.awake.push(obj);
        }
        obj
    }
    fn make(&mut self, i: usize) -> Id {
        if let Some(&o) = self.made.get(&i) {
            return o;
        }
        let o = self.objects[i];
        let class = self.class_of(o);
        let size = parse_numbers(&string(self.value(get(o, "NSFrameSize"))));
        let frame = Rect::new(0.0, 0.0, size.first().copied().unwrap_or(0.0), size.get(1).copied().unwrap_or(0.0));
        let obj = match class.as_str() {
            "NSCustomObject" => {
                let name = string(self.value(get(o, "NSClassName")));
                if name == "NSApplication" {
                    self.owner
                } else {
                    self.instance(&name, |a| msg0(a, sel("init")))
                }
            }
            "NSWindowTemplate" => {
                let name = string(self.value(get(o, "NSWindowClass")));
                let r = parse_numbers(&string(self.value(get(o, "NSWindowRect"))));
                let rect = Rect::new(r[0], r[1], r[2], r[3]);
                let style = msg0(get(o, "NSWindowStyleMask"), sel("integerValue"));
                let init = sel("initWithContentRect:styleMask:backing:defer:");
                let w = self.instance(&name, |a| {
                    let f: extern "C" fn(Id, Sel, Rect, usize, usize, bool) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
                    f(a, init, rect, style, 2, true)
                });
                self.made.insert(i, w);
                msg1(w, sel("setTitle:"), self.value(get(o, "NSWindowTitle")));
                let min = parse_numbers(&string(self.value(get(o, "NSWindowContentMinSize"))));
                if min.len() == 2 {
                    window_state(w).unwrap().min_size = Size { w: min[0], h: min[1] };
                }
                if let Some(v) = uid(get(o, "NSWindowView")) {
                    let view = self.make(v);
                    msg1(w, sel("setContentView:"), view);
                }
                w
            }
            "NSView" | "NSCustomView" => {
                let name = if class == "NSCustomView" { string(self.value(get(o, "NSClassName"))) } else { "NSView".into() };
                let init = sel("initWithFrame:");
                let v = self.instance(&name, |a| {
                    let f: extern "C" fn(Id, Sel, Rect) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
                    f(a, init, frame)
                });
                self.made.insert(i, v);
                let flags = get(o, "NSvFlags");
                if flags != 0 {
                    msg1(v, sel("setAutoresizingMask:"), msg0(flags, sel("integerValue")) & 0x3F);
                }
                let best = get(o, "NSViewWantsBestResolutionOpenGLSurface");
                if best != 0 {
                    msg1(v, sel("setWantsBestResolutionOpenGLSurface:"), msg0(best, sel("boolValue")) & 1);
                }
                if let Some(subs) = uid(get(o, "NSSubviews")) {
                    for sub in self.list(subs) {
                        let child = self.make(sub);
                        msg1(v, sel("addSubview:"), child);
                    }
                }
                v
            }
            "NSMenu" => new_of("NSMenu"),
            "NSMenuItem" => new_of("NSMenuItem"),
            _ => new_of("NSObject"),
        };
        self.made.insert(i, obj);
        obj
    }
}

/// Key-value outlet: the `setLabel:` setter, else an instance variable `label` or `_label`.
fn set_outlet(target: Id, label: &str, value: Id) {
    let mut chars = label.chars();
    let setter = format!("set{}{}:", chars.next().map(|c| c.to_ascii_uppercase()).unwrap_or_default(), chars.as_str());
    if responds(isa(target), sel(&setter)) {
        msg1(target, sel(&setter), value);
        return;
    }
    let offset = ivar_offset(isa(target), label).or_else(|| ivar_offset(isa(target), &format!("_{label}")));
    match offset {
        Some(off) => unsafe { *((target as isize + off) as *mut Id) = retain(value) },
        None => eprintln!("starlight-rt: nib outlet {label} has no setter or ivar on {}", class_name(isa(target))),
    }
}

// ---- NSResponder ----------------------------------------------------------------------------

struct Responder {
    next: Id,
}
fn next_responder(this: Id) -> Id {
    if let Some(v) = view_state(this) {
        return if v.superview != 0 { v.superview } else { v.window };
    }
    state::<Responder>(this).map_or(0, |r| r.next)
}
extern "C" fn resp_next(this: Id, _: Sel) -> Id {
    next_responder(this)
}
extern "C" fn resp_set_next(this: Id, _: Sel, next: Id) {
    match state::<Responder>(this) {
        Some(r) => r.next = next,
        None if view_state(this).is_none() => set_state(this, Responder { next }),
        None => {}
    }
}
extern "C" fn resp_no(_this: Id, _: Sel) -> bool {
    false
}
extern "C" fn resp_yes(_this: Id, _: Sel) -> bool {
    true
}
/// Default event methods hand the event up the responder chain.
extern "C" fn resp_forward(this: Id, cmd: Sel, event: Id) {
    let next = next_responder(this);
    if next != 0 && next != NSAPP.load(Relaxed) {
        msg1(next, cmd, event);
    }
}
/// -interpretKeyEvents: types the events' characters into -insertText:.
extern "C" fn resp_interpret(this: Id, _: Sel, events: Id) {
    for &e in items(events).iter() {
        let chars = event_state(e).map_or(String::new(), |e| e.chars.clone());
        if chars.chars().all(|c| !c.is_control() && (c as u32) < 0xF700) && !chars.is_empty() && responds(isa(this), sel("insertText:")) {
            msg1(this, sel("insertText:"), s(&chars));
        }
    }
}

// ---- NSWindow -------------------------------------------------------------------------------

pub struct Window {
    pub frame: Rect,
    pub sdl: *mut sdl::Window,
    pub sdl_id: u32,
    title: String,
    style: usize,
    content: Id,
    delegate: Id,
    first_responder: Id,
    pub min_size: Size,
    visible: bool,
    mouse_moved: bool,
    fullscreen: bool,
    mouse_down_view: Id,
    id: Id,
    /// Desktop mode: its surface has transparency, for the holes that 3D views are seen through.
    glass: bool,
    /// Desktop mode: the parts that take the mouse, and the window's size then (`desk::shape`).
    cut: Option<(Size, Vec<Rect>)>,
}
unsafe impl Send for Window {}
impl Drop for Window {
    fn drop(&mut self) {
        if desktop() {
            desk::window_gone(self);
        }
    }
}

pub fn window_state(w: Id) -> Option<&'static mut Window> {
    state::<Window>(w)
}
static WINDOWS_BY_SDL: Mutex<Vec<(u32, usize)>> = Mutex::new(Vec::new());
fn window_for_sdl(id: u32) -> Id {
    WINDOWS_BY_SDL.lock().unwrap().iter().find(|w| w.0 == id).map_or(0, |w| w.1)
}

/// Height of a title bar above the content (AppKit frames include it; SDL windows do not).
/// What of a window's frame is above its content: the menu bar of desktop mode (`menubar.rs`). The desktop's title bar does not count.
fn title_bar(window: Id) -> f64 {
    if desktop() { menubar::strip(window) } else { 0.0 }
}

/// What the title bar shows: the user's own title (`STARLIGHT_WINDOW_TITLE`), else the one Roblox sets.
fn shown_title(roblox: &str) -> CString {
    let own = std::env::var("STARLIGHT_WINDOW_TITLE").unwrap_or_default();
    CString::new(if own.is_empty() { roblox } else { &own }.replace('\0', "")).unwrap()
}
/// The picture the launcher names in `STARLIGHT_WINDOW_ICON`, else Starlight's.
fn set_icon(win: *mut sdl::Window) {
    static PNG: &[u8] = include_bytes!("../../../launcher/ui/icon.png"); // icon.svg: rsvg-convert -w 256 -h 256
    unsafe {
        let own = std::env::var("STARLIGHT_WINDOW_ICON").ok().and_then(|p| CString::new(p).ok());
        let mut icon = own.map_or(std::ptr::null_mut(), |p| sdl::SDL_LoadPNG(p.as_ptr()));
        if icon.is_null() {
            icon = sdl::SDL_LoadPNG_IO(sdl::SDL_IOFromConstMem(PNG.as_ptr().cast(), PNG.len()), true);
        }
        if icon.is_null() || !sdl::SDL_SetWindowIcon(win, icon) {
            eprintln!("starlight-rt: window icon: {}", sdl::error());
        }
        sdl::SDL_DestroySurface(icon);
    }
}

extern "C" fn win_init(this: Id, _: Sel, content: Rect, style: usize, _backing: usize, _defer: bool) -> Id {
    let title = shown_title("Roblox");
    let api = if crate::metal::enabled() { sdl::WINDOW_VULKAN } else { sdl::WINDOW_OPENGL };
    let flags = api | sdl::WINDOW_HIDDEN | sdl::WINDOW_HIGH_PIXEL_DENSITY | if style & 8 != 0 { sdl::WINDOW_RESIZABLE } else { 0 };
    let win = unsafe { sdl::SDL_CreateWindow(title.as_ptr(), (content.size.w * point_scale()) as i32, (content.size.h * point_scale()) as i32, flags) };
    if win.is_null() {
        eprintln!("starlight-rt: SDL_CreateWindow: {}", sdl::error());
    } else {
        set_icon(win);
    }
    let sdl_id = unsafe { sdl::SDL_GetWindowID(win) };
    WINDOWS_BY_SDL.lock().unwrap().push((sdl_id, this));
    let frame = content;
    set_state(this, Window {
        frame,
        sdl: win,
        sdl_id,
        title: "Roblox".into(),
        style,
        content: 0,
        delegate: 0,
        first_responder: this,
        min_size: Size::default(),
        visible: false,
        mouse_moved: false,
        fullscreen: false,
        mouse_down_view: 0,
        id: this, glass: false, cut: None,
    });
    let view = msg0(class_named("NSView").unwrap() as Id, sel("alloc"));
    let f: extern "C" fn(Id, Sel, Rect) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    let view = f(view, sel("initWithFrame:"), Rect::new(0.0, 0.0, content.size.w, content.size.h));
    msg1(this, sel("setContentView:"), view);
    release(view);
    app().windows.push(this);
    this
}
fn w(this: Id) -> &'static mut Window {
    window_state(this).expect("not an NSWindow we created")
}
extern "C" fn win_content_view(this: Id, _: Sel) -> Id {
    w(this).content
}
extern "C" fn win_set_content_view(this: Id, _: Sel, view: Id) {
    let old = std::mem::replace(&mut w(this).content, retain(view));
    if old != 0 {
        set_view_window(old, 0);
        release(old);
    }
    let size = content_size(this);
    if let Some(v) = view_state(view) {
        v.frame = Rect::new(0.0, 0.0, size.w, size.h);
        v.superview = 0;
    }
    set_view_window(view, this);
}
fn content_size(this: Id) -> Size {
    let f = w(this).frame;
    Size { w: f.size.w, h: f.size.h - title_bar(this) }
}
extern "C" fn win_frame(this: Id, _: Sel) -> Rect {
    w(this).frame
}
extern "C" fn win_content_rect_for_frame(this: Id, _: Sel, f: Rect) -> Rect {
    Rect::new(f.origin.x, f.origin.y, f.size.w, f.size.h - title_bar(this))
}
extern "C" fn win_frame_rect_for_content(this: Id, _: Sel, c: Rect) -> Rect {
    Rect::new(c.origin.x, c.origin.y, c.size.w, c.size.h + title_bar(this))
}
extern "C" fn win_content_layout_rect(this: Id, _: Sel) -> Rect {
    let s = content_size(this);
    Rect::new(0.0, 0.0, s.w, s.h)
}
extern "C" fn win_set_frame(this: Id, _: Sel, f: Rect, _display: bool) {
    let st = w(this);
    unsafe { sdl::SDL_SetWindowSize(st.sdl, (f.size.w * point_scale()) as i32, (f.size.h * point_scale()) as i32) };
    resized(this, f);
}
extern "C" fn win_set_frame_animate(this: Id, s_: Sel, f: Rect, display: bool, _animate: bool) {
    win_set_frame(this, s_, f, display)
}
extern "C" fn win_set_content_size(this: Id, _: Sel, size: Size) {
    let mut f = w(this).frame;
    f.size = Size { w: size.w, h: size.h + title_bar(this) };
    unsafe { sdl::SDL_SetWindowSize(w(this).sdl, (size.w * point_scale()) as i32, (size.h * point_scale()) as i32) };
    resized(this, f);
}
extern "C" fn win_set_min_size(this: Id, _: Sel, size: Size) {
    w(this).min_size = size;
    unsafe { sdl::SDL_SetWindowMinimumSize(w(this).sdl, size.w as i32, size.h as i32) };
}
extern "C" fn win_title(this: Id, _: Sel) -> Id {
    s(&w(this).title)
}
extern "C" fn win_set_title(this: Id, _: Sel, title: Id) {
    let t = string(title);
    unsafe { sdl::SDL_SetWindowTitle(w(this).sdl, shown_title(&t).as_ptr()) };
    w(this).title = t;
}
extern "C" fn win_order_front(this: Id, _: Sel, _sender: Id) {
    let st = w(this);
    if !st.visible {
        st.visible = true;
        let min = st.min_size;
        unsafe {
            if min.w > 0.0 {
                sdl::SDL_SetWindowMinimumSize(st.sdl, min.w as i32, min.h as i32);
            }
            sdl::SDL_ShowWindow(st.sdl);
            sdl::SDL_RaiseWindow(st.sdl);
            sdl::SDL_StartTextInput(st.sdl);
        }
    }
}
extern "C" fn win_make_key_and_order_front(this: Id, s_: Sel, sender: Id) {
    win_order_front(this, s_, sender);
    become_key(this);
}
fn become_key(this: Id) {
    let previous = std::mem::replace(&mut app().key_window, this);
    if previous == this {
        return;
    }
    if previous != 0 {
        window_notify(previous, "NSWindowDidResignKeyNotification", "windowDidResignKey:");
    }
    window_notify(this, "NSWindowDidBecomeKeyNotification", "windowDidBecomeKey:");
}
fn window_notify(this: Id, name: &str, method: &str) {
    let note = msg_n(class_named("NSNotification").unwrap() as Id, sel("notificationWithName:object:userInfo:"), &[s(name), this, 0]);
    let center = msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter"));
    msg1(center, sel("postNotification:"), note);
    let delegate = w(this).delegate;
    if delegate != 0 && responds(isa(delegate), sel(method)) {
        msg1(delegate, sel(method), note);
    }
}
extern "C" fn win_order_out(this: Id, _: Sel, _sender: Id) {
    w(this).visible = false;
    unsafe { sdl::SDL_HideWindow(w(this).sdl) };
}
extern "C" fn win_is_visible(this: Id, _: Sel) -> bool {
    w(this).visible
}
extern "C" fn win_is_key(this: Id, _: Sel) -> bool {
    app().key_window == this
}
extern "C" fn win_make_key(this: Id, _: Sel) {
    become_key(this)
}
extern "C" fn win_delegate(this: Id, _: Sel) -> Id {
    w(this).delegate
}
extern "C" fn win_set_delegate(this: Id, _: Sel, d: Id) {
    w(this).delegate = d;
}
extern "C" fn win_first_responder(this: Id, _: Sel) -> Id {
    w(this).first_responder
}
extern "C" fn win_make_first_responder(this: Id, _: Sel, r: Id) -> bool {
    let r = if r == 0 { this } else { r };
    let old = w(this).first_responder;
    if old != r && old != 0 && old != this && responds(isa(old), sel("resignFirstResponder")) && msg0(old, sel("resignFirstResponder")) & 0xFF == 0 {
        return false;
    }
    w(this).first_responder = r;
    if r != this && responds(isa(r), sel("becomeFirstResponder")) {
        msg0(r, sel("becomeFirstResponder"));
    }
    true
}
/// Points per SDL window unit: `STARLIGHT_POINT_SCALE=k` reports a Retina-style screen (points = pixels / k,
/// backing scale × k) so Roblox's own high-DPI logic applies. Default 1.
pub fn point_scale() -> f64 {
    static K: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    if desktop() {
        // X11 counts in pixels and only suggests a scale; on Wayland this is 1. A whole one, since X11 cannot stretch a 3D view.
        let k = unsafe { sdl::SDL_GetDisplayContentScale(sdl::SDL_GetPrimaryDisplay()) } as f64;
        return k.round().max(1.0);
    }
    *K.get_or_init(|| std::env::var("STARLIGHT_POINT_SCALE").ok().and_then(|v| v.parse().ok()).filter(|k: &f64| *k >= 1.0).unwrap_or(1.0))
}
pub fn backing_scale(this: Id) -> f64 {
    if desktop() {
        return desk::scale(); // one for all: what is shown gets scaled to the window's real pixels
    }
    let st = w(this);
    let (mut pw, mut lw, mut h) = (0, 0, 0);
    unsafe {
        sdl::SDL_GetWindowSizeInPixels(st.sdl, &mut pw, &mut h);
        sdl::SDL_GetWindowSize(st.sdl, &mut lw, &mut h);
    }
    point_scale() * if lw > 0 { pw as f64 / lw as f64 } else { 1.0 }
}
extern "C" fn win_backing_scale(this: Id, _: Sel) -> f64 {
    backing_scale(this)
}
extern "C" fn win_screen(_this: Id, _: Sel) -> Id {
    main_screen()
}
extern "C" fn win_style(this: Id, _: Sel) -> usize {
    w(this).style
}
extern "C" fn win_set_style(this: Id, _: Sel, style: usize) {
    w(this).style = style;
}
extern "C" fn win_set_accepts_mouse_moved(this: Id, _: Sel, yes: bool) {
    w(this).mouse_moved = yes;
}
extern "C" fn win_accepts_mouse_moved(this: Id, _: Sel) -> bool {
    w(this).mouse_moved
}
extern "C" fn win_toggle_fullscreen(this: Id, _: Sel, _sender: Id) {
    let st = w(this);
    let entering = !st.fullscreen;
    window_notify(this, if entering { "NSWindowWillEnterFullScreenNotification" } else { "NSWindowWillExitFullScreenNotification" }, if entering { "windowWillEnterFullScreen:" } else { "windowWillExitFullScreen:" });
    st.fullscreen = entering;
    unsafe { sdl::SDL_SetWindowFullscreen(st.sdl, entering) };
    if entering {
        st.style |= 1 << 14;
    } else {
        st.style &= !(1 << 14);
    }
    window_notify(this, if entering { "NSWindowDidEnterFullScreenNotification" } else { "NSWindowDidExitFullScreenNotification" }, if entering { "windowDidEnterFullScreen:" } else { "windowDidExitFullScreen:" });
}
extern "C" fn win_number(this: Id, _: Sel) -> isize {
    w(this).sdl_id as isize
}
/// Points are window-local (screen conversions are the identity), so the window under any
/// point is the key window, or else the first one.
extern "C" fn win_number_at_point(_cls: Id, _: Sel, _p: Point, _below: isize) -> isize {
    let key = app().key_window;
    let win = if key != 0 { key } else { app().windows.first().copied().unwrap_or(0) };
    if win == 0 { 0 } else { w(win).sdl_id as isize }
}
extern "C" fn win_occlusion(_this: Id, _: Sel) -> usize {
    2 // NSWindowOcclusionStateVisible
}
extern "C" fn win_convert_rect_to_backing(this: Id, _: Sel, r: Rect) -> Rect {
    let k = backing_scale(this);
    Rect::new(r.origin.x * k, r.origin.y * k, r.size.w * k, r.size.h * k)
}
extern "C" fn win_convert_rect_from_backing(this: Id, _: Sel, r: Rect) -> Rect {
    let k = backing_scale(this);
    Rect::new(r.origin.x / k, r.origin.y / k, r.size.w / k, r.size.h / k)
}
extern "C" fn win_identity_rect(_this: Id, _: Sel, r: Rect) -> Rect {
    r
}
extern "C" fn win_mouse_location(_this: Id, _: Sel) -> Point {
    *MOUSE.lock().unwrap()
}
extern "C" fn win_close(this: Id, _: Sel) {
    win_order_out(this, sel("orderOut:"), 0);
    window_notify(this, "NSWindowWillCloseNotification", "windowWillClose:");
}
extern "C" fn win_ignore(_this: Id, _: Sel) {}
extern "C" fn win_zero(_this: Id, _: Sel) -> isize {
    0
}
extern "C" fn win_yes(_this: Id, _: Sel) -> bool {
    true
}
extern "C" fn win_no(_this: Id, _: Sel) -> bool {
    false
}
extern "C" fn win_nil1(_this: Id, _: Sel, _a: usize) -> Id {
    0
}
extern "C" fn win_ignore1(_this: Id, _: Sel, _a: usize) {}
/// How a view changes its pointer: it asks for this, and then adds its cursors again.
extern "C" fn win_reset_cursor_rects(_this: Id, _: Sel, view: Id) {
    msg0(view, sel("resetCursorRects"));
}
/// ponytail: the rect is ignored, because Roblox's view asks for the whole window; keep rects if a smaller view ever adds one.
extern "C" fn view_add_cursor_rect(_this: Id, _: Sel, _rect: Rect, cursor: Id) {
    msg0(cursor, sel("set"));
}

/// The window was resized to `f` (points): update frames, resize autoresizing views, notify.
fn resized(this: Id, f: Rect) {
    let old = w(this).frame;
    if old.size == f.size {
        w(this).frame = f;
        return;
    }
    w(this).frame = f;
    let content = w(this).content;
    let size = content_size(this);
    if content != 0 {
        let f: extern "C" fn(Id, Sel, Size) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f(content, sel("setFrameSize:"), size);
    }
    window_notify(this, "NSWindowDidResizeNotification", "windowDidResize:");
}

/// -sendEvent:: key events to the first responder, mouse events to the view under the
/// pointer (drags and ups to the view that took the down).
extern "C" fn win_send_event(this: Id, _: Sel, event: Id) {
    let Some(e) = event_state(event) else { return };
    let method = match e.kind {
        1 => "mouseDown:",
        2 => "mouseUp:",
        3 => "rightMouseDown:",
        4 => "rightMouseUp:",
        5 => "mouseMoved:",
        6 => "mouseDragged:",
        7 => "rightMouseDragged:",
        10 => "keyDown:",
        11 => "keyUp:",
        12 => "flagsChanged:",
        22 => "scrollWheel:",
        25 => "otherMouseDown:",
        26 => "otherMouseUp:",
        27 => "otherMouseDragged:",
        _ => return,
    };
    let st = w(this);
    let target = match e.kind {
        10..=12 => st.first_responder,
        1 | 3 | 25 => {
            let v = hit_test(st.content, e.location);
            st.mouse_down_view = v;
            if v != 0 && v != st.first_responder && responds(isa(v), sel("acceptsFirstResponder")) && msg0(v, sel("acceptsFirstResponder")) & 0xFF != 0 {
                win_make_first_responder(this, 0, v);
            }
            v
        }
        2 | 4 | 6 | 7 | 26 | 27 => if st.mouse_down_view != 0 { st.mouse_down_view } else { hit_test(st.content, e.location) },
        5 => if st.mouse_moved { st.first_responder } else { return },
        _ => hit_test(st.content, e.location),
    };
    if target != 0 {
        msg1(target, sel(method), event);
    }
}

// ---- NSView ---------------------------------------------------------------------------------

pub struct View {
    pub frame: Rect,
    pub superview: Id,
    pub window: Id,
    subviews: Vec<Id>,
    hidden: bool,
    autoresizing: usize,
    best_resolution: bool,
    wants_layer: bool,
    /// Set by setLayer: (Roblox's Metal path gives its view a CAMetalLayer).
    layer: Id,
    tracking: Vec<Id>,
}

/// A view going away detaches its subviews (they keep living if retained elsewhere, with no
/// superview or window) and drops what it retained, as NSView's dealloc does.
impl Drop for View {
    fn drop(&mut self) {
        for sub in std::mem::take(&mut self.subviews) {
            if let Some(st) = view_state(sub) {
                st.superview = 0;
            }
            set_view_window(sub, 0);
            release(sub);
        }
        for area in std::mem::take(&mut self.tracking) {
            release(area);
        }
        if desktop() {
            desk::let_go_of_layer(self.layer);
        }
    }
}

pub fn view_state(v: Id) -> Option<&'static mut View> {
    state::<View>(v)
}
fn v(this: Id) -> &'static mut View {
    if view_state(this).is_none() {
        set_state(this, View { frame: Rect::default(), superview: 0, window: 0, subviews: Vec::new(), hidden: false, autoresizing: 0, best_resolution: false, wants_layer: false, layer: 0, tracking: Vec::new() });
    }
    view_state(this).unwrap()
}
fn set_view_window(view: Id, window: Id) {
    let changed = v(view).window != window;
    if changed && desktop() {
        msg1(view, sel("viewWillMoveToWindow:"), window);
    }
    // A view that goes away while the button is down must not get the release.
    if changed && let Some(old) = window_state(v(view).window).filter(|w| w.mouse_down_view == view) {
        old.mouse_down_view = 0;
    }
    v(view).window = window;
    for sub in v(view).subviews.clone() {
        set_view_window(sub, window);
    }
    if changed && responds(isa(view), sel("viewDidMoveToWindow")) {
        msg0(view, sel("viewDidMoveToWindow"));
    }
    if changed && window != 0 {
        msg0(view, sel("updateTrackingAreas")); // AppKit asks views to (re)build tracking areas here
        if desktop() {
            msg0(view, sel("viewDidChangeBackingProperties"));
        }
    }
}
/// The deepest visible view containing `p` (in `view`'s superview coordinates).
fn hit_test(view: Id, p: Point) -> Id {
    if desktop() {
        return desk::view_at(view, p);
    }
    if view == 0 || v(view).hidden {
        return 0;
    }
    let f = v(view).frame;
    if p.x < f.origin.x || p.y < f.origin.y || p.x >= f.origin.x + f.size.w || p.y >= f.origin.y + f.size.h {
        return 0;
    }
    let local = Point { x: p.x - f.origin.x, y: p.y - f.origin.y };
    for &sub in v(view).subviews.iter().rev() {
        let hit = hit_test(sub, local);
        if hit != 0 {
            return hit;
        }
    }
    view
}
extern "C" fn view_init_frame(this: Id, _: Sel, frame: Rect) -> Id {
    v(this).frame = frame;
    this
}
extern "C" fn view_init(this: Id, _: Sel) -> Id {
    v(this);
    this
}
extern "C" fn view_frame(this: Id, _: Sel) -> Rect {
    v(this).frame
}
extern "C" fn view_bounds(this: Id, _: Sel) -> Rect {
    let f = v(this).frame;
    Rect::new(0.0, 0.0, f.size.w, f.size.h)
}
extern "C" fn view_set_frame(this: Id, _: Sel, f: Rect) {
    v(this).frame.origin = f.origin;
    let fsz: extern "C" fn(Id, Sel, Size) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    fsz(this, sel("setFrameSize:"), f.size);
}
extern "C" fn view_set_frame_origin(this: Id, _: Sel, p: Point) {
    v(this).frame.origin = p;
}
/// Resizes, then resizes subviews that are width/height sizable (autoresizing mask 0x12).
extern "C" fn view_set_frame_size(this: Id, _: Sel, size: Size) {
    let old = v(this).frame.size;
    v(this).frame.size = size;
    if old == size {
        return;
    }
    if v(this).window != 0 {
        msg0(this, sel("updateTrackingAreas"));
    }
    let fsz: extern "C" fn(Id, Sel, Size) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    for sub in v(this).subviews.clone() {
        let mask = v(sub).autoresizing;
        let mut s = v(sub).frame.size;
        if mask & 2 != 0 {
            s.w += size.w - old.w;
        }
        if mask & 16 != 0 {
            s.h += size.h - old.h;
        }
        if s != v(sub).frame.size {
            fsz(sub, sel("setFrameSize:"), s);
        }
    }
}
extern "C" fn view_superview(this: Id, _: Sel) -> Id {
    v(this).superview
}
extern "C" fn view_subviews(this: Id, _: Sel) -> Id {
    autorelease(array(v(this).subviews.clone()))
}
extern "C" fn view_add_subview(this: Id, _: Sel, sub: Id) {
    if sub == 0 {
        return; // Qt hands on the content view of a panel, and ours has none
    }
    let old = v(sub).superview;
    if old != 0 {
        v(old).subviews.retain(|&x| x != sub);
    } else {
        retain(sub);
    }
    v(sub).superview = this;
    v(this).subviews.push(sub);
    let window = v(this).window;
    set_view_window(sub, window);
}
/// Ordering among siblings does not matter to us (nothing of ours draws).
extern "C" fn view_add_subview_positioned(this: Id, s_: Sel, sub: Id, _place: isize, _other: Id) {
    view_add_subview(this, s_, sub);
}
extern "C" fn view_remove_from_superview(this: Id, _: Sel) {
    let sup = v(this).superview;
    if sup != 0 {
        v(sup).subviews.retain(|&x| x != this);
        v(this).superview = 0;
        controls::forget_constraints(this);
        set_view_window(this, 0);
        release(this);
    }
}
extern "C" fn view_window(this: Id, _: Sel) -> Id {
    v(this).window
}
extern "C" fn view_is_hidden(this: Id, _: Sel) -> bool {
    v(this).hidden
}
extern "C" fn view_set_hidden(this: Id, _: Sel, h: bool) {
    v(this).hidden = h;
}
extern "C" fn view_autoresizing(this: Id, _: Sel) -> usize {
    v(this).autoresizing
}
extern "C" fn view_set_autoresizing(this: Id, _: Sel, mask: usize) {
    v(this).autoresizing = mask;
}
extern "C" fn view_best_resolution(this: Id, _: Sel) -> bool {
    v(this).best_resolution
}
extern "C" fn view_set_best_resolution(this: Id, _: Sel, yes: bool) {
    v(this).best_resolution = yes;
}
pub fn sdl_error() -> String {
    sdl::error()
}
/// The height of the window that shows `view`, in points.
pub fn window_height(view: Id) -> f64 {
    window_state(view_state(view).map_or(0, |v| v.window)).map_or(0.0, |w| w.frame.size.h)
}
/// The SDL window showing `view`, and the view's size in pixels.
pub fn sdl_window_for_view(view: Id) -> (*mut sdl::Window, u32, u32) {
    let window = view_state(view).map_or(0, |v| v.window);
    let size = view_state(view).map_or(Size::default(), |v| v.frame.size);
    let scale = if window != 0 { backing_scale(window) } else { 1.0 };
    let sdl = window_state(window).map_or(std::ptr::null_mut(), |w| w.sdl);
    (sdl, (size.w * scale).round() as u32, (size.h * scale).round() as u32)
}
/// Whether a view sits in one of Studio's floating panels.
pub fn in_panel(view: Id) -> bool {
    desktop() && view_state(view).is_some_and(|v| v.window != 0 && desk::is_panel(v.window))
}
extern "C" fn view_layer(this: Id, _: Sel) -> Id {
    v(this).layer
}
extern "C" fn view_set_layer(this: Id, _: Sel, layer: Id) {
    let old = std::mem::replace(&mut v(this).layer, retain(layer));
    release(old);
    crate::metal::layer_attached(layer, this);
}
extern "C" fn view_wants_layer(this: Id, _: Sel) -> bool {
    v(this).wants_layer
}
extern "C" fn view_set_wants_layer(this: Id, _: Sel, yes: bool) {
    v(this).wants_layer = yes;
}
fn view_scale(this: Id) -> f64 {
    let window = v(this).window;
    if desktop() || window != 0 && v(this).best_resolution { backing_scale(window) } else { 1.0 }
}
extern "C" fn view_convert_rect_to_backing(this: Id, _: Sel, r: Rect) -> Rect {
    let k = view_scale(this);
    Rect::new(r.origin.x * k, r.origin.y * k, r.size.w * k, r.size.h * k)
}
extern "C" fn view_convert_size_to_backing(this: Id, _: Sel, sz: Size) -> Size {
    let k = view_scale(this);
    Size { w: sz.w * k, h: sz.h * k }
}
extern "C" fn view_convert_rect_from_backing(this: Id, _: Sel, r: Rect) -> Rect {
    let k = view_scale(this);
    Rect::new(r.origin.x / k, r.origin.y / k, r.size.w / k, r.size.h / k)
}
/// Window coordinates of the view's origin.
fn origin_in_window(mut view: Id) -> Point {
    let mut p = Point::default();
    while view != 0 {
        p.x += v(view).frame.origin.x;
        p.y += v(view).frame.origin.y;
        view = v(view).superview;
    }
    p
}
extern "C" fn view_convert_point_from_view(this: Id, _: Sel, p: Point, from: Id) -> Point {
    let a = if from == 0 { Point::default() } else { origin_in_window(from) };
    let b = origin_in_window(this);
    Point { x: p.x + a.x - b.x, y: p.y + a.y - b.y }
}
extern "C" fn view_convert_point_to_view(this: Id, _: Sel, p: Point, to: Id) -> Point {
    let a = origin_in_window(this);
    let b = if to == 0 { Point::default() } else { origin_in_window(to) };
    Point { x: p.x + a.x - b.x, y: p.y + a.y - b.y }
}
extern "C" fn view_convert_rect_to_view(this: Id, s_: Sel, r: Rect, to: Id) -> Rect {
    let o = view_convert_point_to_view(this, s_, r.origin, to);
    Rect { origin: o, size: r.size }
}
extern "C" fn view_convert_rect_from_view(this: Id, s_: Sel, r: Rect, from: Id) -> Rect {
    let o = view_convert_point_from_view(this, s_, r.origin, from);
    Rect { origin: o, size: r.size }
}
extern "C" fn view_add_tracking(this: Id, _: Sel, area: Id) {
    v(this).tracking.push(retain(area));
}
extern "C" fn view_remove_tracking(this: Id, _: Sel, area: Id) {
    let t = &mut v(this).tracking;
    if let Some(i) = t.iter().position(|&a| a == area) {
        release(t.remove(i));
    }
}
extern "C" fn view_tracking_areas(this: Id, _: Sel) -> Id {
    autorelease(array(v(this).tracking.clone()))
}
extern "C" fn view_hit_test(this: Id, _: Sel, p: Point) -> Id {
    hit_test(this, p)
}
extern "C" fn view_mouse_in_rect(_this: Id, _: Sel, p: Point, r: Rect) -> bool {
    p.x >= r.origin.x && p.y >= r.origin.y && p.x < r.origin.x + r.size.w && p.y < r.origin.y + r.size.h
}

// ---- appearance -----------------------------------------------------------------------------

/// Whether the desktop uses a dark theme (SDL asks the desktop portal). A desktop that does not say counts as
/// dark, Roblox's own default.
pub fn dark_mode() -> bool {
    const LIGHT: u32 = 1;
    unsafe { sdl::SDL_GetSystemTheme() != LIGHT }
}
/// -effectiveAppearance of the application, a window or a view: always the desktop's theme.
extern "C" fn effective_appearance(_this: Id, _: Sel) -> Id {
    autorelease(new_of("NSAppearance"))
}
extern "C" fn appearance_name(_this: Id, _: Sel) -> Id {
    s(if dark_mode() { "NSAppearanceNameDarkAqua" } else { "NSAppearanceNameAqua" })
}
extern "C" fn appearance_best_match(_this: Id, _: Sel, names: Id) -> Id {
    best_appearance(items(names), dark_mode())
}
fn best_appearance(names: &[Id], dark: bool) -> Id {
    names.iter().copied().find(|&n| string(n).contains("Dark") == dark).or(names.first().copied()).unwrap_or(0)
}
/// The desktop switched theme: views hear of it as on macOS (Roblox's view posts its theme notification from there).
fn theme_changed(window: Id) {
    fn walk(view: Id) {
        let Some(st) = view_state(view) else { return };
        for sub in st.subviews.clone() {
            walk(sub);
        }
        if responds(isa(view), sel("viewDidChangeEffectiveAppearance")) {
            msg0(view, sel("viewDidChangeEffectiveAppearance"));
        }
    }
    walk(w(window).content);
    webpanel::theme_changed();
}

// ---- NSScreen -------------------------------------------------------------------------------

static MAIN_SCREEN: AtomicUsize = AtomicUsize::new(0);
pub fn main_screen() -> Id {
    let s_ = MAIN_SCREEN.load(Acquire);
    if s_ != 0 {
        return s_;
    }
    sdl_init();
    let obj = new_of("NSScreen");
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    MAIN_SCREEN.store(obj, Release);
    obj
}
pub fn display_bounds(usable: bool) -> Rect {
    let mut r = sdl::Rect { x: 0, y: 0, w: 1920, h: 1080 };
    unsafe {
        let d = sdl::SDL_GetPrimaryDisplay();
        if usable { sdl::SDL_GetDisplayUsableBounds(d, &mut r) } else { sdl::SDL_GetDisplayBounds(d, &mut r) };
    }
    Rect::new(0.0, 0.0, r.w as f64 / point_scale(), r.h as f64 / point_scale())
}
extern "C" fn screen_main(_cls: Id, _: Sel) -> Id {
    main_screen()
}
extern "C" fn screen_screens(_cls: Id, _: Sel) -> Id {
    autorelease(array(vec![main_screen()]))
}
extern "C" fn screen_frame(_this: Id, _: Sel) -> Rect {
    display_bounds(false)
}
extern "C" fn screen_visible_frame(_this: Id, _: Sel) -> Rect {
    display_bounds(true)
}
extern "C" fn screen_scale(_this: Id, _: Sel) -> f64 {
    let k = unsafe { sdl::SDL_GetDisplayContentScale(sdl::SDL_GetPrimaryDisplay()) } as f64;
    point_scale() * if k > 0.0 { k.round().max(1.0) } else { 1.0 }
}
extern "C" fn screen_description(_this: Id, _: Sel) -> Id {
    let (k, v_) = (nsstring("NSScreenNumber"), number(Num::Int(1)));
    let d = crate::objc::collections::dictionary_from(&[(k, v_)], "NSDictionary");
    release(k);
    release(v_);
    autorelease(d)
}
/// The primary display's refresh rate in Hz (SDL_DisplayMode.refresh_rate, at byte 20), or
/// STARLIGHT_DISPLAY_HZ. Roblox paces its frames to what NSScreen reports, vsync or not, so with vsync off (and
/// the launcher's --no-fps-cap) it hears a high rate: then only its own "Maximum Frame Rate" limits it, as on Windows.
pub fn refresh_rate() -> f64 {
    static OVERRIDE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    let made = crate::metal::framegen::on();
    if let Some(hz) = *OVERRIDE.get_or_init(|| reported_rate(std::env::var("STARLIGHT_DISPLAY_HZ").ok(), std::env::var("STARLIGHT_VSYNC").ok()))
        && !made
    {
        return hz;
    }
    let mode = unsafe { sdl::SDL_GetCurrentDisplayMode(sdl::SDL_GetPrimaryDisplay()) };
    let hz = if mode.is_null() { 0.0 } else { f64::from(unsafe { *(mode.add(20) as *const f32) }) };
    // Frame generation fills in every other refresh, so Roblox draws for a screen half as fast (whatever the override says).
    (if hz > 0.0 { hz } else { 60.0 }) / if made { 2.0 } else { 1.0 }
}
/// The refresh rate to report instead of the screen's, if any. Not above 1000: the display link ticks at this rate on the main
/// thread, and 9999 kept it so busy that frames stalled for 30 ms, 20 times a second.
fn reported_rate(hz: Option<String>, vsync: Option<String>) -> Option<f64> {
    hz.and_then(|v| v.parse().ok()).filter(|&v| v > 0.0).or((vsync.as_deref() == Some("immediate")).then_some(1000.0))
}
extern "C" fn screen_max_fps(_this: Id, _: Sel) -> isize {
    refresh_rate().round() as isize
}
/// Fixed refresh (no VRR): the shortest and longest frame intervals are the same.
extern "C" fn screen_refresh_interval(_this: Id, _: Sel) -> f64 {
    1.0 / refresh_rate()
}
extern "C" fn screen_name(_this: Id, _: Sel) -> Id {
    s("Display")
}

// ---- NSEvent --------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Event {
    pub kind: usize,
    pub window: Id,
    pub location: Point,
    pub modifiers: usize,
    pub key_code: u16,
    pub chars: String,
    pub chars_plain: String,
    pub repeat: bool,
    pub delta: Point,
    pub button: isize,
    pub clicks: isize,
    pub timestamp: f64,
    pub precise: bool,
    /// The NSTrackingArea of a mouseEntered:/mouseExited: event.
    pub tracking: Id,
}
pub fn event_state(e: Id) -> Option<&'static mut Event> {
    state::<Event>(e)
}
extern "C" fn ev_tracking(this: Id, _: Sel) -> Id {
    ev(this).tracking
}
fn ev(this: Id) -> &'static Event {
    event_state(this).expect("not an NSEvent we created")
}
extern "C" fn ev_type(this: Id, _: Sel) -> usize {
    ev(this).kind
}
extern "C" fn ev_window(this: Id, _: Sel) -> Id {
    ev(this).window
}
extern "C" fn ev_window_number(this: Id, _: Sel) -> isize {
    let w_ = ev(this).window;
    if w_ == 0 { 0 } else { w(w_).sdl_id as isize }
}
extern "C" fn ev_location(this: Id, _: Sel) -> Point {
    ev(this).location
}
extern "C" fn ev_modifiers(this: Id, _: Sel) -> usize {
    ev(this).modifiers
}
extern "C" fn ev_key_code(this: Id, _: Sel) -> u16 {
    ev(this).key_code
}
extern "C" fn ev_chars(this: Id, _: Sel) -> Id {
    s(&ev(this).chars)
}
extern "C" fn ev_chars_plain(this: Id, _: Sel) -> Id {
    s(&ev(this).chars_plain)
}
extern "C" fn ev_repeat(this: Id, _: Sel) -> bool {
    ev(this).repeat
}
extern "C" fn ev_dx(this: Id, _: Sel) -> f64 {
    ev(this).delta.x
}
extern "C" fn ev_dy(this: Id, _: Sel) -> f64 {
    ev(this).delta.y
}
extern "C" fn ev_zero_f(_this: Id, _: Sel) -> f64 {
    0.0
}
extern "C" fn ev_button(this: Id, _: Sel) -> isize {
    ev(this).button
}
extern "C" fn ev_clicks(this: Id, _: Sel) -> isize {
    ev(this).clicks
}
extern "C" fn ev_timestamp(this: Id, _: Sel) -> f64 {
    ev(this).timestamp
}
extern "C" fn ev_precise(this: Id, _: Sel) -> bool {
    ev(this).precise
}
extern "C" fn ev_one(_this: Id, _: Sel) -> f64 {
    1.0
}
extern "C" fn ev_phase(_this: Id, _: Sel) -> usize {
    0
}
extern "C" fn ev_class_modifiers(_cls: Id, _: Sel) -> usize {
    modifier_flags(unsafe { sdl::SDL_GetModState() })
}
extern "C" fn ev_class_mouse_location(_cls: Id, _: Sel) -> Point {
    *MOUSE.lock().unwrap()
}
extern "C" fn ev_class_buttons(_cls: Id, _: Sel) -> usize {
    MOUSE_BUTTONS.load(Relaxed)
}
/// +addLocalMonitorForEventsMatchingMask:handler: — monitors run before dispatch and may
/// swallow (return nil) or replace the event.
extern "C" fn ev_add_local_monitor(_cls: Id, _: Sel, mask: u64, block: Id) -> Id {
    let token = new_of("NSObject");
    MONITORS.lock().unwrap().push((token, mask, crate::objc::foundation::block_copy(block)));
    autorelease(retain(token))
}
extern "C" fn ev_remove_monitor(_cls: Id, _: Sel, token: Id) {
    MONITORS.lock().unwrap().retain(|m| m.0 != token);
}
static MONITORS: Mutex<Vec<(Id, u64, Id)>> = Mutex::new(Vec::new());
static MOUSE: Mutex<Point> = Mutex::new(Point { x: 0.0, y: 0.0 });
/// While the pointer is disassociated (CGAssociateMouseAndMouseCursorPosition(false)), macOS
/// freezes the cursor where it is (Roblox warps it to the centre first) and mouse events carry
/// raw deltas. SDL's relative mode instead walks a virtual position that stops at the window
/// edges, which would leave Roblox's view (and its mouseMoved: tracking) behind; so while locked,
/// events report this frozen point (window coordinates, origin bottom left).
static LOCKED_AT: Mutex<Option<Point>> = Mutex::new(None);
/// How far the pointer was warped since the last mouse event, while locked (`y` down, as in deltaY). macOS adds that to the
/// next event's delta, and Roblox subtracts it there (shift lock warps to the middle): without it, the camera jumped.
static WARPED: Mutex<Point> = Mutex::new(Point { x: 0.0, y: 0.0 });
/// Desktop mode: how far the program has moved a free pointer since its last event.
static JUMP: Mutex<Option<Point>> = Mutex::new(None);
static MOUSE_BUTTONS: AtomicUsize = AtomicUsize::new(0);

/// SDL_Keymod -> NSEventModifierFlags (CapsLock 1<<16, Shift 1<<17, Control 1<<18,
/// Option 1<<19, Command 1<<20).
fn modifier_flags(m: u16) -> usize {
    let mut f = 0;
    if m & 0x0003 != 0 {
        f |= 1 << 17;
    }
    let (control, command) = if desktop() { (0x0C00, 0x00C0) } else { (0x00C0, 0x0C00) }; // as in `swapped`
    if m & control != 0 {
        f |= 1 << 18;
    }
    if m & 0x0300 != 0 {
        f |= 1 << 19;
    }
    if m & command != 0 {
        f |= 1 << 20;
    }
    if m & 0x2000 != 0 {
        f |= 1 << 16;
    }
    f
}

/// Desktop programs get Ctrl as the Mac's Command key and Super as its Control key: Ctrl+S saves, as everywhere on Linux.
fn swapped(scancode: u32) -> u32 {
    match scancode {
        224 => 227,
        227 => 224,
        228 => 231,
        231 => 228,
        other => other,
    }
}
/// USB HID usage (SDL scancode) -> macOS virtual key code (kVK_*).
pub fn mac_keycode(scancode: u32) -> Option<u16> {
    const LETTERS: [u16; 26] = [0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06];
    const DIGITS: [u16; 10] = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D];
    const FKEYS: [u16; 12] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
    const KEYPAD: [u16; 10] = [0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C, 0x52];
    Some(match scancode {
        4..=29 => LETTERS[scancode as usize - 4],
        30..=39 => DIGITS[scancode as usize - 30],
        40 => 0x24, 41 => 0x35, 42 => 0x33, 43 => 0x30, 44 => 0x31, 45 => 0x1B, 46 => 0x18,
        47 => 0x21, 48 => 0x1E, 49 | 50 => 0x2A, 51 => 0x29, 52 => 0x27, 53 => 0x32, 54 => 0x2B,
        55 => 0x2F, 56 => 0x2C, 57 => 0x39,
        58..=69 => FKEYS[scancode as usize - 58],
        73 => 0x72, 74 => 0x73, 75 => 0x74, 76 => 0x75, 77 => 0x77, 78 => 0x79,
        79 => 0x7C, 80 => 0x7B, 81 => 0x7D, 82 => 0x7E, 83 => 0x47,
        84 => 0x4B, 85 => 0x43, 86 => 0x4E, 87 => 0x45, 88 => 0x4C,
        89..=98 => KEYPAD[scancode as usize - 89],
        99 => 0x41, 100 => 0x0A, 103 => 0x51,
        104 => 0x69, 105 => 0x6B, 106 => 0x71, 107 => 0x6A, 108 => 0x40, 109 => 0x4F, 110 => 0x50, 111 => 0x5A,
        224 => 0x3B, 225 => 0x38, 226 => 0x3A, 227 => 0x37, 228 => 0x3E, 229 => 0x3C, 230 => 0x3D, 231 => 0x36,
        _ => return None,
    })
}

/// The characters AppKit reports for a key: text for printable keys, private-use function
/// key codes (NSUpArrowFunctionKey = 0xF700, ...) for the rest.
fn key_chars(scancode: u32, key: u32) -> String {
    let special = match scancode {
        40 | 88 => Some('\r'),
        41 => Some('\u{1b}'),
        42 => Some('\u{7f}'),
        43 => Some('\t'),
        76 => Some('\u{F728}'),
        82 => Some('\u{F700}'),
        81 => Some('\u{F701}'),
        80 => Some('\u{F702}'),
        79 => Some('\u{F703}'),
        58..=69 => char::from_u32(0xF704 + scancode - 58),
        74 => Some('\u{F729}'),
        77 => Some('\u{F72B}'),
        75 => Some('\u{F72C}'),
        78 => Some('\u{F72D}'),
        73 => Some('\u{F727}'),
        224..=231 | 57 => return String::new(),
        _ => None,
    };
    if let Some(c) = special {
        return c.to_string();
    }
    match char::from_u32(key) {
        Some(c) if !c.is_control() => c.to_string(),
        _ => String::new(),
    }
}
/// The SDL key code (for text keys: the character) a key types with these modifiers (SDL_Keymod), in the user's keyboard layout.
fn typed_key(scancode: u32, mods: u16) -> u32 {
    const CAPS: u16 = 0x2000;
    const NUM: u16 = 0x1000;
    match scancode {
        84..=87 => u32::from(b"/*-+"[scancode as usize - 84]), // the keypad; SDL has its own key codes for it
        89..=99 if mods & NUM != 0 => u32::from(b"1234567890."[scancode as usize - 89]),
        _ => {
            let key = unsafe { sdl::SDL_GetKeyFromScancode(scancode, mods, false) };
            // SDL's layout tables miss Shift with Caps Lock together and answer as for Shift alone.
            let small = |c: char| c.to_lowercase().next().map_or(key, u32::from);
            if mods & CAPS != 0 && mods & 0x3 != 0 { char::from_u32(key).map_or(key, small) } else { key }
        }
    }
}

fn uptime() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

fn make_event(e: Event) -> Id {
    let obj = new_of("NSEvent");
    set_state(obj, e);
    autorelease(obj)
}

/// Runs the local monitors; None when one kept the event.
fn monitored(mut event: Id) -> Option<Id> {
    let kind = ev(event).kind as u64;
    let monitors: Vec<(u64, Id)> = MONITORS.lock().unwrap().iter().map(|m| (m.1, m.2)).collect();
    for (mask, block) in monitors {
        if mask & (1 << kind) != 0 {
            let invoke: extern "C" fn(Id, Id) -> Id = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
            event = invoke(block, event);
            if event == 0 {
                return None;
            }
        }
    }
    Some(event)
}
/// Runs local monitors, then [NSApp sendEvent:]. A desktop program fetches its events from the queue instead.
fn dispatch(event: Id) {
    if desktop() {
        return desk::post(event);
    }
    let Some(event) = monitored(event) else { return };
    let app_obj = NSAPP.load(Acquire);
    app().current_event = event;
    msg1(app_obj, sel("sendEvent:"), event);
}

/// The content height SDL really has, in points. A compositor may size the window without an
/// event reaching us first; a stale height shifts every click vertically.
fn sync_size(window: Id) -> f64 {
    let (mut ww, mut hh) = (0, 0);
    unsafe { sdl::SDL_GetWindowSize(w(window).sdl, &mut ww, &mut hh) };
    let (ww, hh) = (ww as f64 / point_scale(), hh as f64 / point_scale());
    let size = content_size(window);
    if ww > 0.0 && hh > 0.0 && (size.w != ww || size.h != hh) {
        let mut f = w(window).frame;
        f.size = Size { w: ww, h: hh };
        resized(window, f);
        gl::window_resized(window);
    }
    content_size(window).h
}

/// Translates one SDL event into AppKit (called by the main run loop).
pub fn handle_sdl_event(e: &sdl::Event) {
    if (gamepad::EVENT_FIRST..=gamepad::EVENT_LAST).contains(&e.kind()) {
        return gamepad::handle(e);
    }
    let window = window_for_sdl(e.u32(16));
    let mods = modifier_flags(unsafe { sdl::SDL_GetModState() });
    if desktop() && desk::handle(e, window) {
        return;
    }
    let height = if window != 0 && !desktop() { sync_size(window) } else { 0.0 };
    let base = |kind: usize, location: Point| Event {
        kind, window, location, modifiers: mods, key_code: 0, chars: String::new(), chars_plain: String::new(),
        repeat: false, delta: Point::default(), button: 0, clicks: 0, timestamp: uptime(), precise: false, tracking: 0,
    };
    if window != 0 && webpanel::handle(e, window) {
        return;
    }
    match e.kind() {
        sdl::EVENT_SYSTEM_THEME_CHANGED => {
            let windows: Vec<Id> = WINDOWS_BY_SDL.lock().unwrap().iter().map(|w| w.1).collect();
            if desktop() {
                menubar::theme_changed(&windows);
            }
            windows.into_iter().for_each(theme_changed);
        }
        sdl::EVENT_QUIT => {
            msg1(NSAPP.load(Acquire), sel("terminate:"), 0);
        }
        sdl::EVENT_WINDOW_RESIZED | sdl::EVENT_WINDOW_PIXEL_SIZE_CHANGED | sdl::EVENT_WINDOW_DISPLAY_SCALE_CHANGED if window != 0 => {
            let (mut ww, mut hh) = (0, 0);
            unsafe { sdl::SDL_GetWindowSize(w(window).sdl, &mut ww, &mut hh) };
            let mut f = w(window).frame;
            f.size = Size { w: ww as f64 / point_scale(), h: hh as f64 / point_scale() };
            resized(window, f);
            gl::window_resized(window);
        }
        sdl::EVENT_WINDOW_FOCUS_GAINED if window != 0 => {
            set_active(true);
            become_key(window);
        }
        sdl::EVENT_WINDOW_FOCUS_LOST if window != 0 => {
            if app().key_window == window {
                app().key_window = 0;
                window_notify(window, "NSWindowDidResignKeyNotification", "windowDidResignKey:");
            }
            // An in-app web page (its own GTK window) taking focus keeps the app active, as on macOS.
            if !webview::any_shown() {
                set_active(false);
            }
        }
        sdl::EVENT_WINDOW_CLOSE_REQUESTED if window != 0 => {
            let delegate = w(window).delegate;
            let ok = delegate == 0 || !responds(isa(delegate), sel("windowShouldClose:")) || msg1(delegate, sel("windowShouldClose:"), window) & 0xFF != 0;
            if ok {
                msg0(window, sel("close"));
                msg1(NSAPP.load(Acquire), sel("terminate:"), 0);
            }
        }
        sdl::EVENT_KEY_DOWN | sdl::EVENT_KEY_UP if window != 0 => {
            let (scancode, key, down, repeat) = (e.u32(24), e.u32(28), e.0[36] != 0, e.0[37] != 0); // after mod u16 @32, raw u16 @34
            if !desktop() && crate::overlay::key(scancode, e.u16(32), down && !repeat) {
                return; // Starlight's own keys: the game never sees them
            }
            let Some(code) = mac_keycode(if desktop() { swapped(scancode) } else { scancode }) else { return };
            let mut event = base(if down { 10 } else { 11 }, *MOUSE.lock().unwrap());
            if (224..=231).contains(&scancode) || scancode == 57 {
                event.kind = 12; // modifier keys arrive as flagsChanged:
            }
            event.key_code = code;
            event.repeat = repeat;
            event.chars = key_chars(scancode, typed_key(scancode, e.u16(32)));
            event.chars_plain = key_chars(scancode, key);
            if event.kind == 10 && textview::paste_shortcut(w(window).first_responder, mods, &event.chars_plain) {
                return;
            }
            dispatch(make_event(event));
        }
        sdl::EVENT_MOUSE_MOTION if window != 0 => {
            let k = point_scale();
            let (x, y, dx, dy) = (e.f32(28) as f64 / k, e.f32(32) as f64 / k, e.f32(36) as f64 / k, e.f32(40) as f64 / k);
            let p = LOCKED_AT.lock().unwrap().unwrap_or(Point { x, y: height - y });
            *MOUSE.lock().unwrap() = p;
            let warped = std::mem::take(&mut *WARPED.lock().unwrap());
            let buttons = e.u32(24);
            let kind = if buttons & 1 != 0 { 6 } else if buttons & 4 != 0 { 7 } else if buttons & 2 != 0 { 27 } else { 5 };
            let mut event = base(kind, p);
            event.delta = Point { x: dx + warped.x, y: dy + warped.y };
            let movers = update_tracking(window, Some(p), mods);
            let event = make_event(event);
            dispatch(event);
            // Tracking areas with NSTrackingMouseMoved get mouseMoved: whether or not the window
            // accepts mouse-moved events (Roblox's view relies on this for every pointer move).
            if kind == 5 {
                let st = w(window);
                for owner in movers {
                    if !(st.mouse_moved && owner == st.first_responder) {
                        msg1(owner, sel("mouseMoved:"), event);
                    }
                }
            }
        }
        sdl::EVENT_WINDOW_MOUSE_LEAVE if window != 0 => {
            update_tracking(window, None, mods);
        }
        sdl::EVENT_MOUSE_BUTTON_DOWN | sdl::EVENT_MOUSE_BUTTON_UP if window != 0 => {
            let (button, down, clicks) = (e.0[24], e.0[25] != 0, e.0[26]);
            let p = LOCKED_AT.lock().unwrap().unwrap_or(Point { x: e.f32(28) as f64 / point_scale(), y: height - e.f32(32) as f64 / point_scale() });
            // SDL buttons: 1 left, 2 middle, 3 right. AppKit numbers: 0 left, 1 right, 2 middle.
            let (kind, number_) = match button {
                1 => (if down { 1 } else { 2 }, 0),
                3 => (if down { 3 } else { 4 }, 1),
                b => (if down { 25 } else { 26 }, if b == 2 { 2 } else { b as isize - 1 }),
            };
            // The pointer may have moved without a motion event (focus change, warp): move first,
            // so hover state and the click agree.
            let moved = std::mem::replace(&mut *MOUSE.lock().unwrap(), p) != p;
            if moved && down {
                dispatch(make_event(base(5, p)));
            }
            let bit = 1usize << number_;
            if down { MOUSE_BUTTONS.fetch_or(bit, Relaxed) } else { MOUSE_BUTTONS.fetch_and(!bit, Relaxed) };
            let mut event = base(kind, p);
            event.button = number_;
            event.clicks = clicks as isize;
            dispatch(make_event(event));
        }
        sdl::EVENT_MOUSE_WHEEL if window != 0 => {
            let flipped = e.u32(32) == 1;
            let (x, y) = (e.f32(24) as f64, e.f32(28) as f64);
            let k = if flipped { -1.0 } else { 1.0 };
            let mut event = base(22, *MOUSE.lock().unwrap());
            event.delta = Point { x: x * k, y: y * k };
            dispatch(make_event(event));
        }
        _ => {}
    }
}

// ---- menus, cursors, misc -------------------------------------------------------------------

extern "C" fn cursor_shared(_cls: Id, _: Sel) -> Id {
    static CURSOR: AtomicUsize = AtomicUsize::new(0);
    let c = CURSOR.load(Acquire);
    if c != 0 {
        return c;
    }
    let obj = new_of("NSCursor");
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    CURSOR.store(obj, Release);
    obj
}
extern "C" fn cursor_hide(_cls: Id, _: Sel) {
    if !webpanel::hold_cursor(None, Some(false)) {
        unsafe { sdl::SDL_HideCursor() };
    }
}
extern "C" fn cursor_unhide(_cls: Id, _: Sel) {
    if !webpanel::hold_cursor(None, Some(true)) {
        unsafe { sdl::SDL_ShowCursor() };
    }
}

// ---- CoreGraphics ---------------------------------------------------------------------------

/// CGDisplayScreenSize: physical size in millimetres, from the bounds at 96 DPI.
extern "C" fn cg_display_screen_size(display: u32) -> Size {
    let b = cg_display_bounds(display);
    Size { w: b.size.w * 25.4 / 96.0, h: b.size.h * 25.4 / 96.0 }
}
/// The window that locking and moving the pointer is about.
fn pointer_window() -> Id {
    let over = if desktop() { desk::MOUSE_WINDOW.load(Acquire) } else { 0 };
    if over != 0 { over } else { app().key_window }
}
/// CGAssociateMouseAndMouseCursorPosition(false) is how a Mac game locks the pointer:
/// relative mouse mode, with raw deltas in the mouse events.
extern "C" fn cg_associate_mouse(connected: bool) -> i32 {
    let was = *LOCKED_AT.lock().unwrap();
    if was.is_some() == connected {
        // Studio puts the pointer in the middle of its view, locks it, and expects that jump in the next movement.
        *WARPED.lock().unwrap() = JUMP.lock().unwrap().take().unwrap_or_default();
    }
    let key = pointer_window();
    if key != 0 {
        if let Some(p) = was.filter(|_| connected) {
            // SDL's own idea of the position went along with the movement: the pointer comes back where it was locked.
            warp(key, p);
        }
        hold_pointer(key, (!connected).then(|| *MOUSE.lock().unwrap()));
    }
    *LOCKED_AT.lock().unwrap() = (!connected).then(|| *MOUSE.lock().unwrap());
    0
}
/// Relative mouse mode with the pointer held at a point of the window's content; `None` lets it go.
fn hold_pointer(window: Id, at: Option<Point>) {
    // Wayland keeps a held pointer still. X11 only keeps it inside the window, where everyone sees it wander (it stays visible,
    // see `sdl_init`), so there it also gets an area of one pixel. SDL moves no pointer that has an area: that goes first.
    static X11: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let x11 = *X11.get_or_init(|| {
        let driver = unsafe { sdl::SDL_GetCurrentVideoDriver() };
        !driver.is_null() && unsafe { std::ffi::CStr::from_ptr(driver) } == c"x11"
    });
    let sdl_window = w(window).sdl;
    unsafe {
        if x11 && at.is_none() {
            sdl::SDL_SetWindowMouseRect(sdl_window, std::ptr::null());
        }
        sdl::SDL_SetWindowRelativeMouseMode(sdl_window, at.is_some());
        if let Some((x, y)) = at.filter(|_| x11).map(|p| window_pixel(window, p)) {
            sdl::SDL_SetWindowMouseRect(sdl_window, &sdl::Rect { x: x as i32, y: y as i32, w: 1, h: 1 });
        }
    }
}
/// A point of the window's content (origin bottom left) as SDL counts it.
fn window_pixel(window: Id, p: Point) -> (f64, f64) {
    let high = if desktop() { w(window).frame.size.h } else { content_size(window).h };
    (p.x * point_scale(), (high - p.y) * point_scale())
}
/// Moves the pointer to a point of the window's content (origin bottom left).
fn warp(window: Id, p: Point) {
    let (x, y) = window_pixel(window, p);
    unsafe { sdl::SDL_WarpMouseInWindow(w(window).sdl, x as f32, y as f32) };
}
/// Global display coordinates (origin top left) -> the key window's content. Windows have no place on the screen here:
/// `convertRectToScreen:` and `mouseLocation` give window coordinates, so this does too.
extern "C" fn cg_warp(p: Point) -> i32 {
    let key = pointer_window();
    if key != 0 {
        let up = Point { x: p.x, y: display_bounds(false).size.h - p.y };
        let at = if desktop() {
            desk::win_point_from_screen(key, 0, up)
        } else {
            let size = content_size(key);
            Point { x: up.x.clamp(0.0, size.w - 1.0), y: up.y.clamp(1.0, size.h) }
        };
        let from = std::mem::replace(&mut *MOUSE.lock().unwrap(), at);
        match LOCKED_AT.lock().unwrap().as_mut() {
            Some(l) => {
                if (l.x - at.x).abs() >= 1.0 || (l.y - at.y).abs() >= 1.0 {
                    // The pointer is visible there, and SDL does not move a locked one: let go, move, lock again.
                    hold_pointer(key, None);
                    warp(key, at);
                    hold_pointer(key, Some(at));
                }
                *l = at;
                let mut d = WARPED.lock().unwrap();
                *d = Point { x: d.x + at.x - from.x, y: d.y + from.y - at.y };
            }
            None => {
                warp(key, at);
                *JUMP.lock().unwrap() = desktop().then_some(Point { x: at.x - from.x, y: from.y - at.y });
            }
        }
    }
    0
}
extern "C" fn cg_main_display() -> u32 {
    1
}
extern "C" fn cg_display_bounds(_display: u32) -> Rect {
    display_bounds(false)
}
extern "C" fn cg_online_displays(max: u32, out: *mut u32, count: *mut u32) -> i32 {
    unsafe {
        if max > 0 && !out.is_null() {
            *out = 1;
        }
        if !count.is_null() {
            *count = 1;
        }
    }
    0
}
extern "C" fn cg_display_gl_mask(_display: u32) -> u32 {
    1
}
/// CGDisplayIOServicePort: the framebuffer service, whose IOFBMemorySize is the VRAM size.
extern "C" fn ns_inset_rect(r: Rect, dx: f64, dy: f64) -> Rect {
    Rect::new(r.origin.x + dx, r.origin.y + dy, r.size.w - 2.0 * dx, r.size.h - 2.0 * dy)
}

extern "C" fn cg_display_service(_display: u32) -> u32 {
    crate::shims::iokit::DISPLAY_SERVICE
}
extern "C" fn cg_key_state(_source: i32, _key: u16) -> bool {
    false
}
extern "C" fn cg_rect_height(r: Rect) -> f64 {
    r.size.h
}
extern "C" fn cg_rect_width(r: Rect) -> f64 {
    r.size.w
}
extern "C" fn cg_rect_offset(r: Rect, dx: f64, dy: f64) -> Rect {
    Rect::new(r.origin.x + dx, r.origin.y + dy, r.size.w, r.size.h)
}
extern "C" fn ns_rect_fill(_r: Rect) {}
static CG_SIZE_ZERO: Size = Size { w: 0.0, h: 0.0 };
static APPKIT_VERSION: f64 = 2113.0; // macOS 12

// ---- setup ----------------------------------------------------------------------------------

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

static STRINGS: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());

pub fn install() {
    let object = class_named("NSObject");
    let responder_methods = m! {
        "nextResponder" => resp_next, "setNextResponder:" => resp_set_next, "acceptsFirstResponder" => resp_no,
        "becomeFirstResponder" => resp_yes, "resignFirstResponder" => resp_yes,
        "mouseDown:" => resp_forward, "mouseUp:" => resp_forward, "rightMouseDown:" => resp_forward,
        "rightMouseUp:" => resp_forward, "otherMouseDown:" => resp_forward, "otherMouseUp:" => resp_forward,
        "mouseMoved:" => resp_forward, "mouseDragged:" => resp_forward, "rightMouseDragged:" => resp_forward,
        "otherMouseDragged:" => resp_forward, "mouseEntered:" => resp_forward, "mouseExited:" => resp_forward,
        "scrollWheel:" => resp_forward, "keyDown:" => resp_forward, "keyUp:" => resp_forward,
        "flagsChanged:" => resp_forward, "cursorUpdate:" => resp_forward, "interpretKeyEvents:" => resp_interpret,
    };
    let responder = define_class("NSResponder", object, 8, responder_methods, &[]);
    define_class(
        "NSApplication",
        Some(responder),
        8,
        m! {
            "delegate" => app_delegate, "setDelegate:" => app_set_delegate, "run" => app_run,
            "finishLaunching" => app_finish_launching, "stop:" => app_stop, "terminate:" => app_terminate,
            "mainMenu" => app_main_menu, "setMainMenu:" => app_set_main_menu, "windows" => app_windows,
            "keyWindow" => app_key_window, "mainWindow" => app_key_window, "currentEvent" => app_current_event,
            "sendEvent:" => app_send_event, "isActive" => app_is_active, "isRunning" => app_is_running,
            "activateIgnoringOtherApps:" => app_ignore1, "setActivationPolicy:" => app_yes,
            "setPresentationOptions:" => app_ignore1, "presentationOptions" => app_zero,
            "requestUserAttention:" => app_zero, "setApplicationIconImage:" => app_ignore1,
            "updateWindows" => app_zero, "hide:" => app_ignore1, "unhide:" => app_ignore1,
            "setWindowsMenu:" => app_ignore1, "setServicesMenu:" => app_ignore1,
            "registerForRemoteNotificationTypes:" => app_ignore1, "isHidden" => app_zero, "effectiveAppearance" => effective_appearance,
        },
        m! { "sharedApplication" => app_shared },
    );
    let window = define_class(
        "NSWindow",
        Some(responder),
        8,
        m! {
            "initWithContentRect:styleMask:backing:defer:" => win_init, "contentView" => win_content_view,
            "setContentView:" => win_set_content_view, "frame" => win_frame,
            "contentRectForFrameRect:" => win_content_rect_for_frame, "frameRectForContentRect:" => win_frame_rect_for_content,
            "contentLayoutRect" => win_content_layout_rect, "setFrame:display:" => win_set_frame,
            "setFrame:display:animate:" => win_set_frame_animate, "setContentSize:" => win_set_content_size,
            "setContentMinSize:" => win_set_min_size, "setMinSize:" => win_set_min_size,
            "title" => win_title, "setTitle:" => win_set_title, "orderFront:" => win_order_front,
            "orderFrontRegardless" => win_order_front, "makeKeyAndOrderFront:" => win_make_key_and_order_front,
            "orderOut:" => win_order_out, "isVisible" => win_is_visible, "isKeyWindow" => win_is_key,
            "isMainWindow" => win_is_key, "makeKeyWindow" => win_make_key, "makeMainWindow" => win_ignore,
            "delegate" => win_delegate, "setDelegate:" => win_set_delegate, "firstResponder" => win_first_responder,
            "makeFirstResponder:" => win_make_first_responder, "backingScaleFactor" => win_backing_scale,
            "screen" => win_screen, "styleMask" => win_style, "setStyleMask:" => win_set_style,
            "setAcceptsMouseMovedEvents:" => win_set_accepts_mouse_moved, "acceptsMouseMovedEvents" => win_accepts_mouse_moved,
            "toggleFullScreen:" => win_toggle_fullscreen, "windowNumber" => win_number,
            "occlusionState" => win_occlusion, "convertRectToBacking:" => win_convert_rect_to_backing,
            "convertRectFromBacking:" => win_convert_rect_from_backing, "convertRectToScreen:" => win_identity_rect,
            "convertRectFromScreen:" => win_identity_rect, "mouseLocationOutsideOfEventStream" => win_mouse_location,
            "close" => win_close, "performClose:" => win_close, "sendEvent:" => win_send_event,
            "level" => win_zero, "setLevel:" => win_ignore1, "setMovable:" => win_ignore1, "isMovable" => win_yes,
            "isZoomed" => win_no, "isMiniaturized" => win_no, "standardWindowButton:" => win_nil1,
            "center" => win_ignore, "display" => win_ignore, "displayIfNeeded" => win_ignore, "update" => win_ignore,
            "setReleasedWhenClosed:" => win_ignore1, "setRestorable:" => win_ignore1, "setFrameAutosaveName:" => win_ignore1,
            "setCollectionBehavior:" => win_ignore1, "setLevel:" => win_ignore1, "setOpaque:" => win_ignore1,
            "setBackgroundColor:" => win_ignore1, "setHasShadow:" => win_ignore1, "setTitleVisibility:" => win_ignore1,
            "setTitlebarAppearsTransparent:" => win_ignore1, "invalidateCursorRectsForView:" => win_reset_cursor_rects,
            "setAnimationBehavior:" => win_ignore1, "setTabbingMode:" => win_ignore1, "setIgnoresMouseEvents:" => win_ignore1,
            "effectiveAppearance" => effective_appearance, "makeFirstResponder" => win_ignore, "disableCursorRects" => win_ignore, "enableCursorRects" => win_ignore,
        },
        m! { "windowNumberAtPoint:belowWindowWithWindowNumber:" => win_number_at_point },
    );
    let _ = window;
    define_class(
        "NSView",
        Some(responder),
        8,
        m! {
            "initWithFrame:" => view_init_frame, "init" => view_init, "frame" => view_frame, "bounds" => view_bounds,
            "setFrame:" => view_set_frame, "setFrameOrigin:" => view_set_frame_origin, "setFrameSize:" => view_set_frame_size,
            "superview" => view_superview, "subviews" => view_subviews, "addSubview:" => view_add_subview,
            "removeFromSuperview" => view_remove_from_superview, "window" => view_window, "isHidden" => view_is_hidden,
            "setHidden:" => view_set_hidden, "autoresizingMask" => view_autoresizing, "setAutoresizingMask:" => view_set_autoresizing,
            "wantsBestResolutionOpenGLSurface" => view_best_resolution,
            "setWantsBestResolutionOpenGLSurface:" => view_set_best_resolution, "wantsLayer" => view_wants_layer,
            "setWantsLayer:" => view_set_wants_layer, "convertRectToBacking:" => view_convert_rect_to_backing,
            "convertSizeToBacking:" => view_convert_size_to_backing, "convertRectFromBacking:" => view_convert_rect_from_backing,
            "convertPoint:fromView:" => view_convert_point_from_view, "convertPoint:toView:" => view_convert_point_to_view,
            "convertRect:toView:" => view_convert_rect_to_view, "convertRect:fromView:" => view_convert_rect_from_view,
            "addTrackingArea:" => view_add_tracking, "addSubview:positioned:relativeTo:" => view_add_subview_positioned, "removeTrackingArea:" => view_remove_tracking,
            "trackingAreas" => view_tracking_areas, "hitTest:" => view_hit_test, "mouse:inRect:" => view_mouse_in_rect,
            "isFlipped" => resp_no, "isOpaque" => resp_yes, "setAllowedTouchTypes:" => win_ignore1, "setNeedsDisplay:" => win_ignore1, "display" => win_ignore,
            "updateTrackingAreas" => win_ignore, "resetCursorRects" => win_ignore, "discardCursorRects" => win_ignore,
            "addCursorRect:cursor:" => view_add_cursor_rect, "setAutoresizesSubviews:" => win_ignore1,
            "setPostsFrameChangedNotifications:" => win_ignore1, "setLayer:" => view_set_layer, "layer" => view_layer,
            "lockFocus" => win_ignore, "unlockFocus" => win_ignore, "viewDidMoveToWindow" => win_ignore,
            "setTranslatesAutoresizingMaskIntoConstraints:" => win_ignore1, "effectiveAppearance" => effective_appearance,
            "setPostsBoundsChangedNotifications:" => win_ignore1,
        },
        &[],
    );
    textview::install();
    gamepad::install();
    define_class(
        "NSScreen",
        object,
        8,
        m! {
            "depth" => qt::screen_depth, "frame" => screen_frame, "visibleFrame" => screen_visible_frame, "backingScaleFactor" => screen_scale,
             "deviceDescription" => screen_description, "maximumFramesPerSecond" => screen_max_fps,
             "minimumRefreshInterval" => screen_refresh_interval, "maximumRefreshInterval" => screen_refresh_interval,
             "displayUpdateGranularity" => screen_refresh_interval,
             "localizedName" => screen_name },
        m! { "mainScreen" => screen_main, "screens" => screen_screens, "deepestScreen" => screen_main },
    );
    define_class(
        "NSEvent",
        object,
        8,
        m! {
            "type" => ev_type, "window" => ev_window, "windowNumber" => ev_window_number, "locationInWindow" => ev_location,
            "modifierFlags" => ev_modifiers, "keyCode" => ev_key_code, "characters" => ev_chars,
            "charactersIgnoringModifiers" => ev_chars_plain, "isARepeat" => ev_repeat, "deltaX" => ev_dx,
            "deltaY" => ev_dy, "deltaZ" => ev_zero_f, "scrollingDeltaX" => ev_dx, "scrollingDeltaY" => ev_dy,
            "hasPreciseScrollingDeltas" => ev_precise, "buttonNumber" => ev_button, "clickCount" => ev_clicks,
            "timestamp" => ev_timestamp, "pressure" => ev_one, "phase" => ev_phase, "momentumPhase" => ev_phase,
            "isDirectionInvertedFromDevice" => resp_no, "trackingArea" => ev_tracking, "userData" => app_zero,
        },
        m! { "modifierFlags" => ev_class_modifiers, "mouseLocation" => ev_class_mouse_location,
             "pressedMouseButtons" => ev_class_buttons, "addLocalMonitorForEventsMatchingMask:handler:" => ev_add_local_monitor,
             "removeMonitor:" => ev_remove_monitor },
    );
    qt::define();
    define_class("NSAppearance", object, 8, m! { "name" => appearance_name, "bestMatchFromAppearancesWithNames:" => appearance_best_match }, &[]);
    define_class("NSAppleEventDescriptor", object, 8, m! { "paramDescriptorForKeyword:" => desc_param, "stringValue" => desc_string }, &[]);
    define_class("NSTrackingArea", object, 8, m! { "initWithRect:options:owner:userInfo:" => view_init_tracking,
        "rect" => tracking_rect, "options" => tracking_options, "owner" => tracking_owner, "userInfo" => tracking_info }, &[]);
    define_class(
        "CALayer",
        object,
        8,
        m! { "setContentsScale:" => win_ignore1, "contentsScale" => layer_contents_scale, "setBackgroundColor:" => win_ignore1, "setFrame:" => layer_set_frame,
             "addSublayer:" => win_ignore1, "setOpaque:" => win_ignore1, "setContents:" => win_ignore1,
             "setNeedsDisplay" => win_ignore, "removeFromSuperlayer" => win_ignore, "setHidden:" => win_ignore1 },
        m! { "layer" => layer_new },
    );
    gl::install();
    image::install();
    controls::install();
    webview::install();
    runloop::install();
    if desktop() {
        desk::define();
        fonts::define();
    }
    crate::metal::install();

    let mut strings = STRINGS.lock().unwrap();
    for (sym, text) in [
        ("_NSDeviceRGBColorSpace", "NSDeviceRGBColorSpace"),
        ("_NSPasteboardTypeString", "public.utf8-plain-text"),
        ("_NSStringPboardType", "NSStringPboardType"),
        ("_NSWindowDidBecomeKeyNotification", "NSWindowDidBecomeKeyNotification"),
        ("_NSWindowDidResignKeyNotification", "NSWindowDidResignKeyNotification"),
        ("_NSWindowWillEnterFullScreenNotification", "NSWindowWillEnterFullScreenNotification"),
        ("_NSWindowWillExitFullScreenNotification", "NSWindowWillExitFullScreenNotification"),
    ] {
        let st = nsstring(text);
        unsafe { (*header(st)).refs.store(isize::MAX / 2, Relaxed) };
        strings.push((sym, Box::leak(Box::new(st)) as *const usize as usize));
    }
}

extern "C" fn layer_new(cls: Id, _: Sel) -> Id {
    autorelease(create_instance(cls as *mut Class))
}
extern "C" fn layer_set_frame(_this: Id, _: Sel, _r: Rect) {}
/// The main window's backing scale (layers here are not tied to a window).
extern "C" fn layer_contents_scale(_this: Id, _: Sel) -> f64 {
    let w = WINDOWS_BY_SDL.lock().unwrap().first().map_or(0, |w| w.1);
    if w != 0 { backing_scale(w) } else { 1.0 }
}

// ---- Carbon keyboard layout -----------------------------------------------------------------

/// No 'uchr' layout data: callers fall back to the characters in the key events.
extern "C" fn no_input_method() -> Id {
    0
}
extern "C" fn tis_current_layout() -> Id {
    new_of("NSObject")
}
extern "C" fn tis_property(_source: Id, _key: Id) -> Id {
    0
}
extern "C" fn lm_kbd_type() -> u8 {
    40 // ANSI
}
extern "C" fn lm_kbd_last() -> u8 {
    0
}
extern "C" fn kb_layout_type(_kind: i16) -> u32 {
    0 // kKeyboardANSI
}

const CURSOR_UPDATE: usize = 0x04; // NSTrackingCursorUpdate
/// NSTrackingArea: rect in its view's coordinates, options, owner (not retained, as in
/// AppKit), user info, and whether the pointer is inside now.
struct Tracking {
    rect: Rect,
    options: usize,
    owner: Id,
    info: Id,
    inside: bool,
}
impl Drop for Tracking {
    fn drop(&mut self) {
        release(self.info);
    }
}
extern "C" fn view_init_tracking(this: Id, _: Sel, rect: Rect, options: usize, owner: Id, info: Id) -> Id {
    set_state(this, Tracking { rect, options, owner, info: retain(info), inside: false });
    this
}
extern "C" fn tracking_rect(this: Id, _: Sel) -> Rect {
    state::<Tracking>(this).map_or(Rect::default(), |t| t.rect)
}
extern "C" fn tracking_options(this: Id, _: Sel) -> usize {
    state::<Tracking>(this).map_or(0, |t| t.options)
}
extern "C" fn tracking_owner(this: Id, _: Sel) -> Id {
    state::<Tracking>(this).map_or(0, |t| t.owner)
}
extern "C" fn tracking_info(this: Id, _: Sel) -> Id {
    state::<Tracking>(this).map_or(0, |t| t.info)
}

/// mouseMoved: for the pointer over a web page drawn inside the window. As on macOS, a tracking area sees the pointer
/// under a view that covers it. `webpanel` also calls this to make an idle Roblox draw a frame.
fn moved_over_page(window: Id, p: Point) {
    let mods = modifier_flags(unsafe { sdl::SDL_GetModState() });
    let event = make_event(Event {
        kind: 5, window, location: p, modifiers: mods, key_code: 0, chars: String::new(), chars_plain: String::new(), repeat: false,
        delta: Point::default(), button: 0, clicks: 0, timestamp: uptime(), precise: false, tracking: 0,
    });
    for owner in update_tracking(window, Some(p), mods) {
        msg1(owner, sel("mouseMoved:"), event);
    }
}

/// Sends mouseEntered:/mouseExited: to tracking-area owners whose area the pointer (window
/// coordinates, or None when it left the window) crossed. Returns the owners of areas that
/// contain the pointer and asked for mouseMoved: (NSTrackingMouseMoved).
fn update_tracking(window: Id, mouse: Option<Point>, mods: usize) -> Vec<Id> {
    const ENTERED_AND_EXITED: usize = 0x01;
    const MOUSE_MOVED: usize = 0x02;
    let mut movers = Vec::new();
    const IN_VISIBLE_RECT: usize = 0x200;
    fn walk(view: Id, origin: Point, out: &mut Vec<(Id, Rect)>) {
        let Some(st) = view_state(view) else { return };
        if st.hidden {
            return;
        }
        let o = Point { x: origin.x + st.frame.origin.x, y: origin.y + st.frame.origin.y };
        for &area in &st.tracking {
            if let Some(t) = state::<Tracking>(area) {
                let r = if t.options & IN_VISIBLE_RECT != 0 { Rect::new(0.0, 0.0, st.frame.size.w, st.frame.size.h) } else { t.rect };
                out.push((area, Rect::new(o.x + r.origin.x, o.y + r.origin.y, r.size.w, r.size.h)));
            }
        }
        for &sub in &st.subviews {
            walk(sub, o, out);
        }
    }
    let mut areas = Vec::new();
    let mut crossed = false;
    if desktop() {
        desk::tracking_areas(w(window).content, &mut areas);
    } else {
        walk(w(window).content, Point::default(), &mut areas);
    }
    for (area, r) in areas {
        let Some(t) = state::<Tracking>(area) else { continue };
        let inside = mouse.is_some_and(|p| r.contains(p));
        if inside && t.options & MOUSE_MOVED != 0 && t.owner != 0 && responds(isa(t.owner), sel("mouseMoved:")) && !movers.contains(&t.owner) {
            movers.push(t.owner);
        }
        if inside == t.inside {
            continue;
        }
        t.inside = inside;
        let (owner, method) = (t.owner, if inside { "mouseEntered:" } else { "mouseExited:" });
        crossed |= desktop() && t.options & CURSOR_UPDATE != 0;
        if t.options & ENTERED_AND_EXITED == 0 || owner == 0 || !responds(isa(owner), sel(method)) {
            continue;
        }
        let event = Event {
            kind: if inside { 8 } else { 9 }, window, location: mouse.unwrap_or_default(), modifiers: mods, key_code: 0,
            chars: String::new(), chars_plain: String::new(), repeat: false, delta: Point::default(), button: 0, clicks: 0,
            timestamp: uptime(), precise: false, tracking: area,
        };
        msg1(owner, sel(method), make_event(event));
    }
    // The view under the pointer picks the pointer, also when that one was left for the view around it.
    if let Some((area, owner)) = mouse.filter(|_| crossed).and_then(|p| desk::picks_pointer(w(window).content, p)) {
        msg1(owner, sel("cursorUpdate:"), make_event(Event {
            kind: 17, window, location: mouse.unwrap_or_default(), modifiers: mods, key_code: 0, chars: String::new(), chars_plain: String::new(),
            repeat: false, delta: Point::default(), button: 0, clicks: 0, timestamp: uptime(), precise: false, tracking: area,
        }));
    }
    movers
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    crate::objc::foundation::init();
    let mut t = table! {
        "_NSApplicationMain" => ns_application_main, "_NSRectFill" => ns_rect_fill, "_NSInsetRect" => ns_inset_rect,
        "_CGAssociateMouseAndMouseCursorPosition" => cg_associate_mouse, "_CGWarpMouseCursorPosition" => cg_warp,
        "_CGMainDisplayID" => cg_main_display, "_CGDisplayBounds" => cg_display_bounds,
        "_CGDisplayScreenSize" => cg_display_screen_size,
        "_CGGetOnlineDisplayList" => cg_online_displays, "_CGDisplayIDToOpenGLDisplayMask" => cg_display_gl_mask,
        "_CGDisplayIOServicePort" => cg_display_service, "_CGEventSourceKeyState" => cg_key_state,
        "_CGRectGetHeight" => cg_rect_height, "_CGRectGetWidth" => cg_rect_width, "_CGRectOffset" => cg_rect_offset,
        "_TISCopyInputMethodKeyboardLayoutOverride" => no_input_method, "_TISCopyCurrentKeyboardLayoutInputSource" => tis_current_layout, "_TISCopyCurrentKeyboardInputSource" => tis_current_layout, "_TISGetInputSourceProperty" => tis_property,
        "_LMGetKbdType" => lm_kbd_type, "_LMGetKbdLast" => lm_kbd_last, "_KBGetLayoutType" => kb_layout_type,
    };
    t.extend([
        ("_NSApp", NSAPP.as_ptr() as usize),
        ("_NSAppKitVersionNumber", &APPKIT_VERSION as *const f64 as usize),
        ("_CGSizeZero", &CG_SIZE_ZERO as *const Size as usize),
    ]);
    t.extend(STRINGS.lock().unwrap().iter().copied());
    t.extend(gl::symbols());
    t.extend(qt::symbols());
    t.extend(pasteboard::symbols());
    t.extend(image::symbols());
    t.extend(desk::symbols());
    t.extend(cfsocket::symbols());
    t.extend(fonts::symbols());
    t.extend(runloop::symbols());
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shift lock: Roblox locks the pointer, warps it to the middle and takes the warp off the next event's delta.
    #[test]
    fn typed_characters() {
        // Scancodes: 8 e, 31 the 2, 36 the 7, 93 keypad 5; SDL answers for a US keyboard while no window is open.
        let typed = |keys: &[(u32, u16)]| keys.iter().map(|&(s, m)| super::key_chars(s, super::typed_key(s, m))).collect::<String>();
        assert_eq!(typed(&[(8, 0), (8, 0x1), (8, 0x2000), (8, 0x2001), (8, 0x2002)]), "eEEee");
        assert_eq!(typed(&[(31, 0x2000), (36, 0x1), (36, 0x2001), (93, 0x1000), (93, 0), (84, 0)]), "2&&5/");
    }
    #[test]
    fn reported_refresh_rate() {
        let rate = |hz: Option<&str>, vsync: Option<&str>| super::reported_rate(hz.map(Into::into), vsync.map(Into::into));
        assert_eq!([rate(None, None), rate(None, Some("mailbox")), rate(None, Some("fifo")), rate(Some("0"), None)], [None; 4]);
        assert_eq!((rate(None, Some("immediate")), rate(Some("144"), Some("immediate"))), (Some(1000.0), Some(144.0)));
    }
    #[test]
    fn a_warp_counts_as_movement() {
        // SAFETY: the only test that opens a window, and nothing else reads this variable.
        unsafe { std::env::set_var("SDL_VIDEO_DRIVER", "dummy") };
        crate::objc::foundation::init();
        install();
        app_shared(0, sel("sharedApplication"));
        let window = win_init(msg0(class_named("NSWindow").unwrap() as Id, sel("alloc")), sel("init"), Rect::new(90.0, 50.0, 800.0, 600.0), 8, 0, false);
        app().key_window = window;
        let motion = |x: f32, y: f32, dx: f32, dy: f32| {
            let mut e = sdl::Event([0; 128]);
            e.0[..4].copy_from_slice(&sdl::EVENT_MOUSE_MOTION.to_le_bytes());
            e.0[16..20].copy_from_slice(&w(window).sdl_id.to_le_bytes());
            for (i, v) in [x, y, dx, dy].iter().enumerate() {
                e.0[28 + i * 4..32 + i * 4].copy_from_slice(&v.to_le_bytes());
            }
            handle_sdl_event(&e);
            let e = ev(app().current_event);
            ([e.location.x, e.location.y], [e.delta.x, e.delta.y])
        };
        let global = |x: f64, y: f64| Point { x, y: display_bounds(false).size.h - y }; // window point -> what Roblox passes
        assert_eq!(motion(100.0, 500.0, 5.0, 6.0), ([100.0, 100.0], [5.0, 6.0]));
        cg_associate_mouse(false);
        cg_warp(global(400.0, 300.0));
        assert_eq!(motion(103.0, 504.0, 3.0, 4.0), ([400.0, 300.0], [303.0, -196.0]), "the warp is in the first delta, y down");
        assert_eq!(motion(106.0, 508.0, 3.0, 4.0), ([400.0, 300.0], [3.0, 4.0]), "and only there");
        cg_warp(global(400.0, 300.0));
        assert_eq!(motion(109.0, 512.0, 3.0, 4.0).1, [3.0, 4.0], "a warp to the same place is no movement");
        cg_associate_mouse(true);
        assert_eq!(ev_class_mouse_location(0, sel("mouseLocation")), Point { x: 400.0, y: 300.0 });
    }
}

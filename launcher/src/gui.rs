//! Starlight's GUI: GTK3 windows holding a WebKitGTK view (webkit2gtk-4.1, loaded with dlopen so the CLI works
//! without it). The interface is `ui/index.html` (HTML/CSS/JS, embedded in the binary); the same page is the
//! launcher window and, with `body.popup`, the loading popup. Page → native: `window.webkit.messageHandlers.
//! starlight.postMessage(json)`; native → page: `starlight.receive(json)`. Windows are frameless: the page draws
//! the title bar, and native code starts moves and resizes from real button presses (needed on Wayland).

use crate::studio::STUDIO;
use crate::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

type G = *mut c_void;

macro_rules! api {
    ($($name:ident: fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        struct Api { $($name: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
        fn load_api() -> Option<Api> {
            Some(Api { $($name: unsafe {
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($a),*) $(-> $r)?>(sym(concat!(stringify!($name), "\0"))?)
            },)* })
        }
    };
}
fn sym(name: &str) -> Option<*mut c_void> {
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr().cast()) };
    if p.is_null() {
        eprintln!("starlight: GUI: missing {}", name.trim_end_matches('\0'));
        None
    } else {
        Some(p)
    }
}

api! {
    gtk_init_check: fn(*mut c_int, *mut c_void) -> c_int;
    g_set_prgname: fn(*const c_char);
    gtk_window_new: fn(c_int) -> G;
    gtk_window_set_title: fn(G, *const c_char);
    gtk_window_set_default_size: fn(G, c_int, c_int);
    gtk_window_resize: fn(G, c_int, c_int);
    gtk_window_set_decorated: fn(G, c_int);
    gtk_window_set_position: fn(G, c_int);
    gtk_window_set_keep_above: fn(G, c_int);
    gtk_window_present: fn(G);
    gtk_window_iconify: fn(G);
    gtk_window_maximize: fn(G);
    gtk_window_unmaximize: fn(G);
    gtk_window_is_maximized: fn(G) -> c_int;
    gtk_window_begin_move_drag: fn(G, c_int, c_int, c_int, u32);
    gtk_window_begin_resize_drag: fn(G, c_int, c_int, c_int, c_int, u32);
    gtk_widget_set_size_request: fn(G, c_int, c_int);
    gtk_widget_set_app_paintable: fn(G, c_int);
    gtk_widget_get_screen: fn(G) -> G;
    gdk_screen_get_rgba_visual: fn(G) -> G;
    gtk_widget_set_visual: fn(G, G);
    gtk_widget_get_allocated_width: fn(G) -> c_int;
    gtk_widget_get_allocated_height: fn(G) -> c_int;
    gtk_widget_get_visible: fn(G) -> c_int;
    gtk_container_add: fn(G, G);
    gtk_widget_show_all: fn(G);
    gtk_widget_hide: fn(G);
    gtk_widget_destroy: fn(G);
    gtk_main: fn();
    gtk_main_quit: fn();
    gdk_event_get_button: fn(G, *mut u32) -> c_int;
    gdk_event_get_coords: fn(G, *mut f64, *mut f64) -> c_int;
    gdk_event_get_root_coords: fn(G, *mut f64, *mut f64) -> c_int;
    gdk_event_get_time: fn(G) -> u32;
    g_signal_connect_data: fn(G, *const c_char, *const c_void, *mut c_void, *const c_void, c_int) -> u64;
    g_idle_add: fn(*const c_void, *mut c_void) -> u32;
    g_free: fn(*mut c_void);
    webkit_user_content_manager_new: fn() -> G;
    webkit_user_content_manager_register_script_message_handler: fn(G, *const c_char) -> c_int;
    webkit_web_view_new_with_user_content_manager: fn(G) -> G;
    webkit_web_view_load_html: fn(G, *const c_char, *const c_char);
    webkit_web_view_get_settings: fn(G) -> G;
    webkit_settings_set_enable_write_console_messages_to_stdout: fn(G, c_int);
    webkit_web_view_set_background_color: fn(G, *const [f64; 4]);
    webkit_web_view_evaluate_javascript: fn(G, *const c_char, isize, *const c_char, *const c_char, G, G, G);
    webkit_javascript_result_get_js_value: fn(G) -> G;
    jsc_value_to_string: fn(G) -> *mut c_char;
    gtk_menu_new: fn() -> G;
    gtk_menu_item_new_with_label: fn(*const c_char) -> G;
    gtk_menu_shell_append: fn(G, G);
    gtk_box_new: fn(c_int, c_int) -> G;
    gtk_window_set_titlebar: fn(G, G);
    gtk_css_provider_new: fn() -> G;
    gtk_css_provider_load_from_data: fn(G, *const c_char, isize, *mut G) -> c_int;
    gtk_style_context_add_provider_for_screen: fn(G, G, u32);
    gdk_screen_get_default: fn() -> G;
    gtk_widget_get_window: fn(G) -> G;
    gdk_window_set_invalidate_handler: fn(G, *const c_void);
    gdk_window_process_updates: fn(G, c_int);
    gdk_window_freeze_updates: fn(G);
    gdk_window_thaw_updates: fn(G);
    g_timeout_add_full: fn(c_int, u32, *const c_void, *mut c_void, *const c_void) -> u32;
    gdk_window_get_display: fn(G) -> G;
    gdk_display_get_monitor_at_window: fn(G, G) -> G;
    gdk_monitor_get_refresh_rate: fn(G) -> c_int;
    g_object_ref: fn(G) -> G;
    g_object_unref: fn(G);
}

static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
fn api() -> &'static Api {
    API.get().and_then(Option::as_ref).expect("gui::init first")
}

/// Loads GTK and WebKitGTK and initialises GTK (main thread). False when either is missing or there is no display.
pub fn init() -> bool {
    API.get_or_init(|| unsafe {
        // WebKit's DMA-BUF renderer is kept (GPU rendering): without it WebKit rasterises every frame on the CPU,
        // a whole core while the star field animates. WEBKIT_DISABLE_DMABUF_RENDERER=1 still turns it off.
        if libc::dlopen(c"libwebkit2gtk-4.1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() {
            return None;
        }
        let api = load_api()?;
        // The Wayland app id: matches starlight.desktop (icon, taskbar grouping).
        (api.g_set_prgname)(c"starlight".as_ptr());
        if (api.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            return None;
        }
        // Our windows draw everything themselves. GTK's client-side frame (used so KDE adds no title bar, see
        // `page`) gets no shadow, border or margin.
        let css = c"window.csd, window.csd decoration, decoration { box-shadow: none; border: none; margin: 0; padding: 0; border-radius: 0; background: transparent; } .titlebar, headerbar { min-height: 0; padding: 0; margin: 0; border: none; background: none; box-shadow: none; }";
        let provider = (api.gtk_css_provider_new)();
        (api.gtk_css_provider_load_from_data)(provider, css.as_ptr(), -1, std::ptr::null_mut());
        (api.gtk_style_context_add_provider_for_screen)((api.gdk_screen_get_default)(), provider, 800); // USER priority
        Some(api)
    })
    .is_some()
}

/// Runs `f` on the GTK main thread (from any thread).
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    extern "C" fn trampoline(data: *mut c_void) -> c_int {
        let f = unsafe { Box::from_raw(data as *mut Box<dyn FnOnce()>) };
        f();
        0 // G_SOURCE_REMOVE
    }
    let boxed: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    unsafe { (api().g_idle_add)(trampoline as *const c_void, Box::into_raw(boxed).cast()) };
}

// ---- pages ------------------------------------------------------------------------------------

type Handler = Box<dyn FnMut(&'static Page, Value)>;

pub struct Page {
    window: G,
    view: G,
    popup: bool,
    /// The pointer is over the title bar's drag area (the page reports enter/leave).
    drag: AtomicBool,
    handler: RefCell<Handler>,
    on_close: RefCell<Box<dyn FnMut(&'static Page)>>,
}

impl Page {
    pub fn send(&self, message: &Value) {
        if std::env::var_os("STARLIGHT_DEBUG_GUI").is_some() {
            eprintln!("starlight: GUI send {message}");
        }
        // Messages before the page has loaded (window-state events at show) are dropped.
        self.eval(&format!("window.starlight && starlight.receive({message})"));
    }
    fn eval(&self, script: &str) {
        let script = CString::new(script).unwrap_or_default();
        let n = std::ptr::null_mut();
        unsafe { (api().webkit_web_view_evaluate_javascript)(self.view, script.as_ptr(), -1, std::ptr::null(), std::ptr::null(), n, n, n) };
    }
    /// Development: runs `STARLIGHT_DEBUG_GUI_JS` in the page.
    fn debug_script(&self) {
        if cfg!(feature = "dev") && let Some(js) = std::env::var_os("STARLIGHT_DEBUG_GUI_JS") {
            self.eval(&js.to_string_lossy());
        }
    }
    pub fn show(&self) {
        unsafe {
            (api().gtk_widget_show_all)(self.window);
            (api().gtk_window_present)(self.window);
        }
    }
    pub fn hide(&self) {
        unsafe { (api().gtk_widget_hide)(self.window) };
    }
    pub fn visible(&self) -> bool {
        unsafe { (api().gtk_widget_get_visible)(self.window) != 0 }
    }
    fn destroy(&self) {
        unsafe { (api().gtk_widget_destroy)(self.window) };
    }
}

fn connect(obj: G, signal: &CStr, handler: *const c_void, data: *const Page, after: bool) {
    unsafe { (api().g_signal_connect_data)(obj, signal.as_ptr(), handler, data as *mut c_void, std::ptr::null(), after as c_int) };
}

/// A frameless window showing the UI page. `popup`: the loading popup's layout.
fn page(title: &str, size: (i32, i32), popup: bool, verbose: bool, lite: bool, handler: Handler) -> &'static Page {
    let a = api();
    unsafe {
        let window = (a.gtk_window_new)(0);
        let title = CString::new(title).unwrap_or_default();
        (a.gtk_window_set_title)(window, title.as_ptr());
        (a.gtk_window_set_default_size)(window, size.0, size.1);
        (a.gtk_window_set_decorated)(window, 0);
        // An undecorated GTK3 window asks KWin for server-side decorations (a KDE title bar). An empty client-side
        // title bar makes GTK ask for client-side mode instead, so no title bar is drawn at all.
        (a.gtk_window_set_titlebar)(window, (a.gtk_box_new)(0, 0));
        (a.gtk_window_set_position)(window, 1); // centre
        if !popup {
            (a.gtk_widget_set_size_request)(window, 720, 460);
        }
        // Transparent window: the page draws the rounded corners.
        (a.gtk_widget_set_app_paintable)(window, 1);
        let visual = (a.gdk_screen_get_rgba_visual)((a.gtk_widget_get_screen)(window));
        if !visual.is_null() {
            (a.gtk_widget_set_visual)(window, visual);
        }
        let manager = (a.webkit_user_content_manager_new)();
        (a.webkit_user_content_manager_register_script_message_handler)(manager, c"starlight".as_ptr());
        let view = (a.webkit_web_view_new_with_user_content_manager)(manager);
        (a.webkit_web_view_set_background_color)(view, &[0.0, 0.0, 0.0, 0.0]);
        full_refresh_rate((a.webkit_web_view_get_settings)(view));
        if std::env::var_os("STARLIGHT_DEBUG_GUI").is_some() {
            (a.webkit_settings_set_enable_write_console_messages_to_stdout)((a.webkit_web_view_get_settings)(view), 1);
        }
        (a.gtk_container_add)(window, view);
        let page: &'static Page = Box::leak(Box::new(Page {
            window,
            view,
            popup,
            drag: AtomicBool::new(false),
            handler: RefCell::new(handler),
            on_close: RefCell::new(Box::new(|p| p.hide())),
        }));
        connect(manager, c"script-message-received::starlight", on_script as *const c_void, page, false);
        connect(view, c"event", on_event as *const c_void, page, false);
        connect(view, c"button-press-event", on_press as *const c_void, page, false);
        connect(window, c"realize", on_realize as *const c_void, page, false);
        connect(window, c"window-state-event", on_state as *const c_void, page, true);
        connect(window, c"delete-event", on_delete as *const c_void, page, false);
        let html = CString::new(ui_html(&title.to_string_lossy(), popup, verbose, lite)).unwrap_or_default();
        (a.webkit_web_view_load_html)(view, html.as_ptr(), c"starlight://ui/".as_ptr());
        page
    }
}

/// GTK 3 draws a window like ours at most 60 times a second: its clock does not learn the screen's rate when the
/// drawing goes through OpenGL, as WebKit's does. So while the window is in use we draw each new picture of the page
/// ourselves, at the screen's rate; WebKit makes the next one when the last is drawn, and none while nothing moves.
/// The star field always moves, but slowly: a second after the last input GTK's 60 a second do, for a third of the work.
extern "C" fn on_realize(widget: G, _data: *mut c_void) {
    unsafe { (api().gdk_window_set_invalidate_handler)((api().gtk_widget_get_window)(widget), on_invalidate as *const c_void) };
}
/// The windows waiting to be drawn, when the last drawing was due, and the last pointer movement, key press or the like.
static TO_DRAW: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static DUE: Mutex<Option<Instant>> = Mutex::new(None);
static INPUT: Mutex<Option<Instant>> = Mutex::new(None);
extern "C" fn on_event(_view: G, _event: G, _data: *mut c_void) -> c_int {
    *INPUT.lock().unwrap() = Some(Instant::now());
    0 // go on
}
extern "C" fn on_invalidate(window: G, _region: G) {
    let now = Instant::now();
    let in_use = INPUT.lock().unwrap().is_some_and(|t| now - t < Duration::from_secs(1));
    let mut waiting = TO_DRAW.lock().unwrap();
    if !in_use || waiting.contains(&(window as usize)) {
        return;
    }
    waiting.push(window as usize);
    let mut due = DUE.lock().unwrap();
    // One period after the last one was due, so that whole milliseconds of waiting still average to the right rate.
    let next = due.map_or(now, |d| d + Duration::from_nanos(crate::vblank::PERIOD.load(Relaxed))).max(now);
    *due = Some(next);
    let wait = ((next - now).as_micros() as u32 + 500) / 1000;
    const REDRAW: c_int = 120; // GDK_PRIORITY_REDRAW
    unsafe {
        (api().gdk_window_freeze_updates)(window); // else GTK's clock draws in between
        (api().g_timeout_add_full)(REDRAW, wait, draw_now as *const c_void, (api().g_object_ref)(window), std::ptr::null());
    }
}
extern "C" fn draw_now(window: *mut c_void) -> c_int {
    TO_DRAW.lock().unwrap().retain(|&w| w != window as usize);
    let a = api();
    unsafe {
        let monitor = (a.gdk_display_get_monitor_at_window)((a.gdk_window_get_display)(window), window);
        let rate = if monitor.is_null() { 0 } else { (a.gdk_monitor_get_refresh_rate)(monitor) }; // in mHz
        if let 20_000..=1_000_000 = rate {
            crate::vblank::PERIOD.store(1_000_000_000_000 / rate as u64, Relaxed);
        }
        (a.gdk_window_thaw_updates)(window);
        (a.gdk_window_process_updates)(window, 1);
        (a.g_object_unref)(window);
    }
    0 // G_SOURCE_REMOVE
}

/// Lets the page follow the screen's refresh rate: WebKit holds pages near 60 updates a second on faster screens.
/// Looked up by name, because an older WebKit lacks these functions; its pages stay at 60.
fn full_refresh_rate(settings: G) {
    let find = |name: &CStr| Some(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }).filter(|p| !p.is_null());
    let (Some(all), Some(by_name), Some(set), Some(unref)) = (
        find(c"webkit_settings_get_all_features"),
        find(c"webkit_feature_list_find"),
        find(c"webkit_settings_set_feature_enabled"),
        find(c"webkit_feature_list_unref"),
    ) else {
        return;
    };
    unsafe {
        let all: extern "C" fn() -> G = std::mem::transmute(all);
        let by_name: extern "C" fn(G, *const c_char) -> G = std::mem::transmute(by_name);
        let set: extern "C" fn(G, G, c_int) = std::mem::transmute(set);
        let unref: extern "C" fn(G) = std::mem::transmute(unref);
        let list = all();
        let near_60 = by_name(list, c"PreferPageRenderingUpdatesNear60FPS".as_ptr());
        if !near_60.is_null() {
            set(settings, near_60, 0);
        }
        unref(list);
    }
}

extern "C" fn on_script(_manager: G, result: G, data: *mut c_void) {
    let page = unsafe { &*(data as *const Page) };
    let a = api();
    let text = unsafe {
        let p = (a.jsc_value_to_string)((a.webkit_javascript_result_get_js_value)(result));
        let s = CStr::from_ptr(p).to_string_lossy().into_owned();
        (a.g_free)(p.cast());
        s
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return };
    if std::env::var_os("STARLIGHT_DEBUG_GUI").is_some() {
        // Never a password: a profile's in the window, or the answer to a game's question.
        let secret = v["op"] == "password" || v["cmd"] == "answer";
        eprintln!("starlight: GUI message {}", if secret { v["cmd"].to_string() } else { text });
    }
    match v["cmd"].as_str() {
        Some("drag-region") => page.drag.store(v["on"].as_bool().unwrap_or(false), Relaxed),
        Some("minimize") => unsafe { (a.gtk_window_iconify)(page.window) },
        Some("maximize") => unsafe {
            if (a.gtk_window_is_maximized)(page.window) != 0 { (a.gtk_window_unmaximize)(page.window) } else { (a.gtk_window_maximize)(page.window) }
        },
        Some("close") => (page.on_close.borrow_mut())(page),
        _ => (page.handler.borrow_mut())(page, v),
    }
}

/// Frameless windows: a press near the border resizes, on the title bar's drag area moves.
extern "C" fn on_press(view: G, event: G, data: *mut c_void) -> c_int {
    let page = unsafe { &*(data as *const Page) };
    let a = api();
    let (mut button, mut x, mut y, mut rx, mut ry) = (0u32, 0.0, 0.0, 0.0, 0.0);
    unsafe {
        (a.gdk_event_get_button)(event, &mut button);
        (a.gdk_event_get_coords)(event, &mut x, &mut y);
        (a.gdk_event_get_root_coords)(event, &mut rx, &mut ry);
    }
    if button != 1 {
        return 0;
    }
    let time = unsafe { (a.gdk_event_get_time)(event) };
    let (w, h) = unsafe { ((a.gtk_widget_get_allocated_width)(view) as f64, (a.gtk_widget_get_allocated_height)(view) as f64) };
    const B: f64 = 6.0;
    if !page.popup && unsafe { (a.gtk_window_is_maximized)(page.window) } == 0 {
        // GdkWindowEdge: NW 0, N 1, NE 2, W 3, E 4, SW 5, S 6, SE 7.
        let edge = match (x < B, x > w - B, y < B, y > h - B) {
            (true, _, true, _) => Some(0),
            (_, true, true, _) => Some(2),
            (true, _, _, true) => Some(5),
            (_, true, _, true) => Some(7),
            (_, _, true, _) => Some(1),
            (_, _, _, true) => Some(6),
            (true, ..) => Some(3),
            (_, true, ..) => Some(4),
            _ => None,
        };
        if let Some(edge) = edge {
            unsafe { (a.gtk_window_begin_resize_drag)(page.window, edge, 1, rx as c_int, ry as c_int, time) };
            return 1;
        }
    }
    if page.drag.load(Relaxed) {
        unsafe { (a.gtk_window_begin_move_drag)(page.window, 1, rx as c_int, ry as c_int, time) };
        return 1;
    }
    0
}

extern "C" fn on_state(_window: G, _event: G, data: *mut c_void) -> c_int {
    let page = unsafe { &*(data as *const Page) };
    page.send(&json!({ "maximized": unsafe { (api().gtk_window_is_maximized)(page.window) } != 0 }));
    0
}

extern "C" fn on_delete(_window: G, _event: G, data: *mut c_void) -> c_int {
    let page: &'static Page = unsafe { &*(data as *const Page) };
    (page.on_close.borrow_mut())(page);
    1 // handled: on_close decides
}

const INDEX: &str = include_str!("../ui/index.html");
const STYLE: &str = include_str!("../ui/style.css");
pub const ICON: &str = include_str!("../ui/icon.svg");

/// The theme's colours for the in-game overlay ("bg=#..,fg=#..,dim=#..,a1=#..,a2=#.."): the built-in theme's custom
/// properties, then custom.css's on top (hex colours only).
pub fn overlay_theme() -> String {
    let custom = fs::read_to_string(custom_css_path()).unwrap_or_default();
    let var = |name: &str| {
        [STYLE, custom.as_str()].iter().filter_map(|css| {
            css.rmatch_indices(&format!("{name}:")).next().map(|(i, _)| css[i + name.len() + 1..].trim_start())
                .and_then(|v| v.split([';', '}', '\n']).next()).map(str::trim).filter(|v| v.starts_with('#')).map(str::to_owned)
        }).next_back()
    };
    [("bg", "--bg-1"), ("fg", "--text"), ("dim", "--text-dim"), ("a1", "--accent-1"), ("a2", "--accent-2")]
        .iter().filter_map(|(k, css)| var(css).map(|v| format!("{k}={v}"))).collect::<Vec<_>>().join(",")
}

fn custom_css_path() -> PathBuf {
    config_path().with_file_name("custom.css")
}
fn custom_css() -> String {
    fs::read_to_string(custom_css_path()).unwrap_or_default()
}

fn ui_html(title: &str, popup: bool, verbose: bool, lite: bool) -> String {
    let mut class = Vec::new();
    if popup {
        class.push("popup");
    }
    if verbose {
        class.push("verbose");
    }
    if lite {
        class.push("lite");
    }
    INDEX.replace(">Starting Roblox<", &format!(">{title}<"))
        .replace("/*STYLE*/", STYLE)
        .replace("/*CUSTOM*/", &custom_css().replace("</style", ""))
        .replace("data:image/svg+xml;base64,/*ICON*/", &crate::icons::launcher_url(&load_config().unwrap_or_default()))
        .replace("/*BODYCLASS*/", &class.join(" "))
}

// ---- the application --------------------------------------------------------------------------

/// The launcher window's process has `main` and counts the games it started; a game's process has `popup` (while loading).
#[derive(Default)]
struct Windows {
    main: Option<&'static Page>,
    popup: Option<&'static Page>,
    games: usize,
    /// A game was asked for and its popup is not up yet: the window waits for it before it hides.
    starting: bool,
}
thread_local! {
    static APP: RefCell<Windows> = RefCell::new(Windows::default());
}

fn state(config: &Config) -> Value {
    let mods: Vec<String> = walk(&mods_dir()).into_iter().filter_map(|p| Some(p.strip_prefix(mods_dir()).ok()?.display().to_string())).collect();
    let roblox = PLAYER.installed().unwrap_or_else(|| "not installed".into());
    let about = [
        ("Starlight", env!("CARGO_PKG_VERSION").to_owned()),
        ("Roblox", roblox),
        ("Roblox Studio", STUDIO.installed().unwrap_or_else(|| "not installed".into())),
        ("Renderer", if config.env.get("STARLIGHT_METAL").is_some_and(|v| v == "0") { "OpenGL".into() } else { "Metal on Vulkan".into() }),
        ("Profile", crate::profiles::load().unwrap_or_default().name(&crate::profiles::active())),
        ("Config", config_path().display().to_string()),
        ("Mods", mods_dir().display().to_string()),
        ("Data", data_dir().display().to_string()),
    ];
    json!({
        "settings": settings_json(config),
        "profiles": crate::profiles::gui_state(),
        "editor": editor(config),
        "studio": studio_groups(),
        "version": format!("v{}", env!("CARGO_PKG_VERSION")),
        "icons": { "launcher": crate::icons::launcher_url(config), "window": crate::icons::game_url(config) },
        "customCss": custom_css_path().display().to_string(),
        "mods": mods,
        "custom": customise::gui_state(&current_app()),
        "effects": crate::effects::gui_state(config),
        "effectsKey": item("set:effects.hotkey".into(), "Key in games", "Turns on the next profile, or turns effects off.", "key", json!(config.effects.hotkey)),
        "about": about,
        "servers": crate::servers::recent(40).into_iter().map(|mut v| {
            let (place, job) = (v["place"].as_u64().unwrap_or(0), v["job"].as_str().unwrap_or_default().to_owned());
            v["link"] = json!(crate::servers::join_link(place, &job));
            v
        }).collect::<Vec<_>>(),
    })
}

fn item(id: String, label: &str, desc: &str, kind: &str, value: Value) -> Value {
    json!({ "id": id, "label": label, "desc": desc, "kind": kind, "value": value })
}
fn group(name: &str, items: Vec<Value>) -> Value {
    json!({ "name": name, "items": items })
}

/// The last update check (at start, or Check in Settings → Updates): the newest versions.
type Check = Option<Result<String>>; // None: not checked yet
struct Newest {
    roblox: Check,
    starlight: Check,
    studio: Check,
}
static UPDATES: std::sync::Mutex<Newest> = std::sync::Mutex::new(Newest { roblox: None, starlight: None, studio: None });
static CHECKED: AtomicBool = AtomicBool::new(false);

/// Checks Roblox, Starlight and (if installed) Studio for updates; a notice when one has any.
fn check_updates() -> Option<String> {
    let (roblox, starlight) = (PLAYER.latest(), update::starlight_latest());
    let studio = STUDIO.installed().map(|_| STUDIO.latest());
    let mut new = Vec::new();
    if let (Ok(v), Some(have)) = (&roblox, PLAYER.installed()) && *v != have {
        new.push("Roblox".to_owned());
    }
    if let (Some(Ok(v)), Some(have)) = (&studio, STUDIO.installed()) && *v != have {
        new.push("Roblox Studio".to_owned());
    }
    if let Ok(v) = &starlight && update::newer(v, update::VERSION) {
        new.push(format!("Starlight {v}"));
    }
    *UPDATES.lock().unwrap() = Newest { roblox: Some(roblox), starlight: Some(starlight), studio };
    (!new.is_empty()).then(|| format!("Update available: {}. Install it in Settings → Updates.", new.join(" and ")))
}
/// An update of Roblox or Studio to install: none installed yet, or the last check found a newer one.
fn pending(app: &App, newest: impl Fn(&Newest) -> &Check) -> bool {
    let have = app.installed();
    have.is_none() || matches!(newest(&UPDATES.lock().unwrap()), Some(Ok(v)) if have.as_ref() != Some(v))
}
/// A newer Starlight release the last check found.
fn starlight_pending() -> Option<String> {
    match &UPDATES.lock().unwrap().starlight {
        Some(Ok(v)) if update::newer(v, update::VERSION) => Some(v.clone()),
        _ => None,
    }
}
fn app_row(id: &str, app: &App, newest: &Check, none: &str) -> Value {
    let (desc, button) = match (app.installed(), newest) {
        (None, _) => (none.to_owned(), "Install"),
        (Some(h), Some(Ok(v))) if h == *v => (format!("{h}: up to date."), "Check again"),
        (Some(h), Some(Ok(v))) => (format!("Installed: {h}. New: {v}. Close {} before you update.", app.name), "Update"),
        (Some(h), Some(Err(e))) => (format!("Installed: {h}. The check failed: {e}"), "Check again"),
        (Some(h), None) => (format!("Installed: {h}. Checking…"), "Check"),
    };
    item(id.into(), app.name, &desc, "action", json!(button))
}
fn studio_row() -> Value {
    app_row("action:studio", &STUDIO, &UPDATES.lock().unwrap().studio, "Not installed yet: it downloads the first time you start it (about 600 MB).")
}
/// The Studio page.
fn studio_groups() -> Vec<Value> {
    let copy = |label: &str, desc: &str, text: String| item(String::new(), label, desc, "copy", json!(text));
    let me = crate::studio::command_path();
    let entry = json!({ "mcpServers": { "roblox-studio": { "command": me, "args": ["studio-mcp"] } } });
    vec![
        group("Version", vec![studio_row()]),
        group("Files and links", vec![item("studio:links".into(), "Open in Studio",
            "Place files (.rbxl, .rbxlx) and the website's Edit in Studio open here, and Studio gets an entry in the app menu. Signing in through the browser needs this; the code under \"Use another device\" works without it. Turning it off gives them back to the program that had them.",
            "bool", json!(crate::studio::registered()))]),
        group("AI assistants (MCP)", vec![
            copy("Claude Code", "Run this command once in a terminal.", format!("claude mcp add roblox-studio -- {} studio-mcp", crate::quoted(&me))),
            copy("Other assistants", "Add this to the assistant's list of MCP servers.", entry.to_string()),
            item(String::new(), "In Studio", "Open a place, then the Assistant's settings → MCP Servers, and turn on \"Enable Studio as MCP server\". Studio has to be running while the assistant works.", "note", Value::Null),
        ]),
    ]
}
fn update_rows() -> Vec<Value> {
    let starlight_new = UPDATES.lock().unwrap().starlight.clone();
    let mut rows = vec![app_row("action:roblox", &PLAYER, &UPDATES.lock().unwrap().roblox, "Not installed yet: it downloads the first time you play.")];
    if STUDIO.installed().is_some() {
        rows.push(studio_row());
    }
    let releases = "github.com/qkyubit/Starlight-ROBLOX-Client/releases";
    let (desc, button) = match &starlight_new {
        _ if update::release_dir().is_none() => (format!("Development build {}: update it with git.", update::VERSION), "Check again"),
        Some(Ok(v)) if update::newer(v, update::VERSION) => (format!("Installed: {}. New: {v} (what's new: {releases}). Your settings, mods and login stay.", update::VERSION), "Update"),
        Some(Ok(_)) => (format!("{}: up to date.", update::VERSION), "Check again"),
        Some(Err(e)) => (format!("Installed: {}. The check failed: {e}", update::VERSION), "Check again"),
        None => (format!("Installed: {}. Checking…", update::VERSION), "Check"),
    };
    rows.push(item("action:starlight".into(), "Starlight", &desc, "action", json!(button)));
    rows
}

/// The Settings page: Starlight's own settings, Roblox's client settings and the allowlisted FastFlags.
fn editor(config: &Config) -> Value {
    let s = settings_json(config);
    let set = |key: &str, label: &str, desc: &str, kind: &str| item(format!("set:{key}"), label, desc, kind, s[key].clone());
    let choice = |key: &str, label: &str, desc: &str, options: &[(&str, &str)]| {
        let mut v = set(key, label, desc, "choice");
        v["options"] = json!(options);
        v
    };
    let number = |key: &str, label: &str, desc: &str, (min, max, step): (f64, f64, f64), percent: bool| {
        let mut v = set(key, label, desc, "number");
        v["min"] = json!(min);
        v["max"] = json!(max);
        v["step"] = json!(step);
        v["percent"] = json!(percent);
        v
    };
    let (outputs, inputs) = audio_devices();
    let device = |key: &str, label: &str, desc: &str, default: &str, list: Vec<String>| {
        let mut v = set(key, label, desc, "choice");
        let mut options = vec![(String::new(), default.to_owned())];
        let chosen = v["value"].as_str().unwrap_or_default().to_owned();
        if !chosen.is_empty() && !list.contains(&chosen) {
            options.push((chosen.clone(), format!("{chosen} (not found)")));
        }
        options.extend(list.into_iter().map(|d| (d.clone(), d)));
        v["options"] = json!(options);
        v["select"] = json!(true);
        v
    };
    let mtu = fs::read_to_string(data_dir().join("mtu")).map(|m| m.trim().to_owned()).unwrap_or_else(|_| "not measured".into());
    let mut measure = item("action:mtu".into(), "Measure MTU now", &format!("Current: {mtu}. Probes towards {}.", config.mtu_target), "action", json!("Measure"));
    measure["busy"] = json!(false);
    // Starlight's own settings: one list of groups per tab (`tab-<name>` in index.html).
    let general = vec![
        group("Updates", update_rows()),
        group("Performance", vec![
            set("gamemode", "GameMode", "Ask Feral GameMode to optimise the system while Roblox runs.", "bool"),
            set("cores", "CPU cores", &format!("How many of your {} cores Roblox may use, the fastest first. 0 = all, which is fastest; fewer leave room for other programs.", cores().len()), "number"),
            number("memory_cap_gb", "Soft memory cap", "GiB of RAM Roblox is told it has, so it keeps its caches smaller. 0 = off.", (0.0, 256.0, 1.0), false),
            number("hard_memory_cap_gb", "Hard memory cap", "GiB of RAM and swap. Roblox is closed at once when it uses more, whatever you are doing in a game; a message warns you at 90 %. 0 = off.", (0.0, 256.0, 1.0), false),
        ]),
        group("Starting and closing", vec![
            set("launcher.skip", "Skip the launcher", "Starting Starlight starts Roblox right away. Back to this window: right-click Starlight in the app menu and choose Settings, run \"starlight settings\", start Starlight again while Roblox runs, or use the tray icon.", "bool"),
            set("close_on_leave", "Close Roblox when you leave a game", "Instead of going back to Roblox's menus. Teleports within a game don't count.", "bool"),
        ]),
        group("Controller", vec![
            number("stick_dead_zone", "Stick dead zone", "How far a stick must move before it counts. Raise it if your character or camera drifts by itself. From the next launch.", (0.0, 0.5, 0.01), true),
        ]),
        group("Game window", vec![{
            let mut title = set("window.title", "Title", "What the game window is called: any text, or one of these. From the next launch.", "text");
            title["presets"] = json!(["Roblox", "Roblox Player", "Starlight"]);
            title
        }]),
        group("Discord", vec![
            set("discord.enabled", "Rich Presence", "Shows the game you play on your Discord profile.", "bool"),
            set("discord.application_id", "Application ID", "The Discord application named on your profile: Starlight's own by default, or your own app's ID (discord.com/developers). Empty: off.", "text"),
            choice("discord.buttons", "Profile buttons", "Join server lets friends join your exact server.", &[("game", "View game"), ("game_and_server", "View game + Join server"), ("none", "None")]),
        ]),
    ];
    let graphics = vec![
        group("Rendering", vec![
            choice("renderer", "Renderer", "Metal shows Roblox's full effects tier; OpenGL is its reduced tier.", &[("metal", "Metal"), ("gl", "OpenGL")]),
            device("gpu", "GPU", "Which graphics card renders. Automatic takes the separate card if there is one. Metal only.", "Automatic", gpus()),
            choice("vsync", "Vsync", "On waits for the screen: even, but a little later. Fast never waits and shows the newest frame, without tearing; Roblox still draws at the screen's rate. Off lifts that limit too, up to the Maximum Frame Rate set in Roblox, and may tear (often only in full screen). OpenGL has only on and off.", &[("fifo", "On (FIFO)"), ("mailbox", "Fast (Mailbox)"), ("immediate", "Off (Immediate)")]),
        ]),
        group("Upscaling", {
            let missing: Vec<&str> = [("DLSS", crate::dlss::installed()), ("XeSS", crate::xess::installed())].into_iter().filter(|f| !f.1).map(|f| f.0).collect();
            let missing = if missing.is_empty() { String::new() } else { format!(" Not downloaded yet: {} (FSR 1 is used until then).", missing.join(", ")) };
            let mut download = item("action:dlss".into(), "Download DLSS",
                &format!("Downloads NVIDIA's DLSS SDK files (about 70 MB, frame generation included) from NVIDIA's GitHub and links them here (needs gcc). By downloading you accept NVIDIA's DLSS SDK license: {}", crate::dlss::LICENSE_URL),
                "action", json!(if crate::dlss::generates() { "Check again" } else { "Download" }));
            download["busy"] = json!(false);
            let mut xess = item("action:xess".into(), "Download XeSS",
                &format!("Downloads Intel's XeSS library (about 78 MB) from Intel's GitHub. By downloading you accept Intel's license: {}", crate::xess::LICENSE_URL),
                "action", json!(if crate::xess::installed() { "Check again" } else { "Download" }));
            xess["busy"] = json!(false);
            vec![
                download,
                xess,
                choice("upscaling.render_scale", "Render scale", "Renders the 3D scene smaller and upscales it: Quality 67 %, Balanced 58 %, Performance 50 %. Faster when the GPU is the limit; the UI stays sharp. Metal only.", &[("native", "Native"), ("quality", "Quality"), ("balanced", "Balanced"), ("performance", "Performance")]),
                choice("upscaling.upscaler", "Upscaler", &format!("For a scene below native. FSR 1 and FSR 3.1 work on any GPU: FSR 1 costs least, FSR 3.1 builds up detail over several frames. DLSS needs an NVIDIA RTX GPU; XeSS suits Intel and other recent GPUs. FSR 3.1, DLSS and XeSS replace Roblox's MSAA.{missing}"), &[("fsr1", "FSR 1"), ("fsr3", "FSR 3.1"), ("dlss", "DLSS"), ("xess", "XeSS"), ("bilinear", "Bilinear")]),
                number("upscaling.fsr_sharpness", "FSR 1 sharpening", "Stops: 0 = sharpest, 2 = mild.", (0.0, 2.0, 0.05), false),
                choice("upscaling.dlss_preset", "DLSS model", "K: best quality. M: NVIDIA's pick for performance mode. Default: NVIDIA chooses.", &[("K", "K"), ("M", "M"), ("L", "L"), ("J", "J"), ("default", "Default")]),
                number("upscaling.dlss_sharpness", "FSR 3.1, DLSS and XeSS sharpening", "Stops: 0 = sharpest, 2 = mild.", (0.0, 2.0, 0.05), false),
                choice("upscaling.frame_generation", "Frame generation", &format!("Shows a made-up picture between every two frames: smoother, but controls react a little later. Needs FSR 3.1, DLSS or XeSS upscaling. DLSS needs a GeForce RTX 40 or newer; FSR 3 works on any GPU.{}",
                    if crate::dlss::generates() { "" } else { " DLSS is not downloaded yet: press Download DLSS above." }), &[("off", "Off"), ("dlss", "DLSS"), ("fsr3", "FSR 3")]),
            ]
        }),
    ];
    let overlay = vec![
        group("Overlay", vec![
            set("overlay.hotkey", "Overlay key", "Shows or hides the in-game overlay. Click, then press the key (with Ctrl, Shift, Alt if you like).", "key"),
            choice("overlay.position", "Stats position", "Corner of the game window for the stats panel.", &[("top-left", "Top left"), ("top-right", "Top right"), ("bottom-left", "Bottom left"), ("bottom-right", "Bottom right")]),
            set("overlay.fps", "Frame rate", "Frames per second.", "bool"),
            set("overlay.frame_time", "Frame time", "Average milliseconds per frame.", "bool"),
            set("overlay.server", "Server location", "Where the game server is (geo-IP).", "bool"),
            set("overlay.memory", "Memory", "Memory Roblox uses.", "bool"),
        ]),
        group("Region", vec![
            set("region.toast", "Server location toast", "Says where the server is when you join a game.", "bool"),
            set("region.country", "Your country", "Two-letter code (DE, US, GB). When a server is elsewhere, a toast offers one rejoin through Roblox's matchmaking. Empty: no offers.", "text"),
            set("region.rejoin_key", "Rejoin key", "Takes the rejoin offer while its toast shows.", "key"),
        ]),
    ];
    let mut proxy = vec![choice(
        "proxy.mode",
        "Proxy",
        "For Roblox's login, menus and downloads, and for Starlight's own downloads. From the next launch.",
        &[("off", "Off"), ("desktop", "Follow desktop"), ("custom", "Own")],
    )];
    if config.proxy.mode == "custom" {
        proxy.push(set("proxy.address", "Address", "Like socks5://127.0.0.1:1080 or http://user:password@host:8080. A password is saved as plain text.", "text"));
    }
    if config.proxy.mode != "off" {
        proxy.push(set("proxy.game_traffic", "Game traffic too", "Off: games and voice connect directly, which is fastest. On needs a SOCKS5 proxy that carries UDP; with any other, games don't connect.", "bool"));
        proxy.push(item("action:proxy".into(), "Try it", "Asks Roblox through the proxy.", "action", json!("Test")));
    }
    let network = vec![
        group("Connection", vec![
            set("auto_mtu", "Use measured MTU", "Cap Roblox's packets to your connection's MTU (fewer lost packets on VPNs).", "bool"),
            measure,
        ]),
        group("Proxy", proxy),
        group("Privacy", vec![
            set("block_telemetry", "Block telemetry", "Refuse Roblox's telemetry and analytics hosts.", "bool"),
        ]),
    ];
    let sound = vec![
        group("Output", vec![
            device("audio.output", "Output device", "", "System default", outputs),
            number("audio.output_volume", "Output volume", "Before Roblox's own volume.", (0.0, 2.0, 0.05), true),
        ]),
        group("Microphone", vec![
            set("audio.microphone", "Microphone", "Off: Roblox gets no microphone at all.", "bool"),
            device("audio.input", "Input device", "", "System default", inputs),
            number("audio.input_volume", "Input volume", "Microphone gain.", (0.0, 2.0, 0.05), true),
        ]),
    ];

    // Roblox's client settings, grouped by the catalog; the rest under Other.
    let xml = fs::read_to_string(client_settings_path(config)).unwrap_or_default();
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for s in client_settings::parse(&xml) {
        let known = catalog::CLIENT.iter().find(|c| c.0 == s.name);
        let (g, label, desc) = known.map_or(("Other", s.name.as_str(), ""), |c| (c.1, c.2, c.3));
        let mut v = item(format!("client:{}", s.name), label, desc, &s.kind, json!(s.value));
        v["pinned"] = json!(config.client_pins.contains_key(&s.name));
        v["raw"] = json!(s.name);
        match groups.iter_mut().find(|(n, _)| n == g) {
            Some((_, items)) => items.push(v),
            None => groups.push((g.to_owned(), vec![v])),
        }
    }
    let order = |g: &str| ["Graphics", "Window", "Sound", "Controls", "Interface", "Other"].iter().position(|x| *x == g).unwrap_or(9);
    groups.sort_by_key(|(g, _)| order(g));
    let roblox: Vec<Value> = groups.into_iter().map(|(g, items)| group(&g, items)).collect();

    // Allowlisted FastFlags with their configured values (null = Roblox's default).
    let mut flag_groups: Vec<(String, Vec<Value>)> = Vec::new();
    for name in allowlist().unwrap_or_default() {
        let known = catalog::FLAGS.iter().find(|c| c.0 == name);
        let (g, label, desc) = known.map_or(("Other", name.as_str(), ""), |c| (c.1, c.2, c.3));
        let value = config.fflags.get(&name).map_or(Value::Null, |v| json!(flag_string(v)));
        let mut v = item(format!("flag:{name}"), label, desc, catalog::flag_kind(&name), value);
        v["raw"] = json!(name);
        match flag_groups.iter_mut().find(|(n, _)| n == g) {
            Some((_, items)) => items.push(v),
            None => flag_groups.push((g.to_owned(), vec![v])),
        }
    }
    let order = |g: &str| ["Graphics", "Grass", "Level of detail", "Other", "Windows renderers"].iter().position(|x| *x == g).unwrap_or(9);
    flag_groups.sort_by_key(|(g, _)| order(g));
    let flags: Vec<Value> = flag_groups.into_iter().map(|(g, items)| group(&g, items)).collect();

    let starlight = json!({ "general": general, "graphics": graphics, "overlay": overlay, "network": network, "sound": sound });
    json!({ "starlight": starlight, "roblox": roblox, "robloxRunning": home_in_use(config), "flags": flags })
}

/// The GPUs as the runtime names them (STARLIGHT_GPU), cached per process.
fn gpus() -> Vec<String> {
    static GPUS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    GPUS.get_or_init(|| {
        let out = Command::new(runtime_binary()).arg("--gpus").stderr(Stdio::null()).output();
        out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default()
    }).clone()
}

/// Sound devices as the runtime's SDL sees them (names match STARLIGHT_AUDIO_OUT/IN), cached per process.
fn audio_devices() -> (Vec<String>, Vec<String>) {
    static DEVICES: std::sync::OnceLock<(Vec<String>, Vec<String>)> = std::sync::OnceLock::new();
    DEVICES.get_or_init(|| {
        let out = Command::new(runtime_binary()).arg("--audio-devices").stderr(Stdio::null()).output();
        let v: Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
        let list = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        (list("output"), list("input"))
    }).clone()
}

/// An edit from the Settings page: `set:` Starlight config, `client:` Roblox's settings file, `flag:` a FastFlag.
fn apply_edit(config: &Config, id: &str, value: &Value) -> Result<Config> {
    if let Some(key) = id.strip_prefix("set:") {
        return set_setting(key, value);
    }
    if let Some(name) = id.strip_prefix("client:") {
        if home_in_use(config) {
            return Err("Roblox is running: it rewrites its settings when it exits. Close it first.".into());
        }
        let path = client_settings_path(config);
        let xml = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let s = client_settings::parse(&xml).into_iter().find(|s| s.name == name).ok_or(format!("no client setting {name}"))?;
        let v = client_settings::normalise(&s.kind, value.as_str().unwrap_or_default())?;
        fs::write(&path, client_settings::set(&xml, name, &v)?).map_err(|e| e.to_string())?;
        return if config.client_pins.contains_key(name) { edit_config(&format!("client_pins.{name}"), Some(toml_edit::value(v))) } else { load_config() };
    }
    if let Some(name) = id.strip_prefix("flag:") {
        if !allowlist().unwrap_or_default().iter().any(|f| f == name) {
            return Err(format!("{name} is not on Roblox's allowlist"));
        }
        let item = match (value, catalog::flag_kind(name)) {
            (Value::Null, _) => None,
            (v, "bool") => Some(toml_edit::value(v.as_str() == Some("true") || v.as_bool() == Some(true))),
            (v, "int") => Some(toml_edit::value(v.as_str().and_then(|s| s.trim().parse::<i64>().ok()).or(v.as_i64()).ok_or(format!("{name}: not a whole number"))?)),
            (v, _) => Some(toml_edit::value(v.as_str().unwrap_or_default())),
        };
        let c = edit_config(&format!("fflags.{name}"), item)?;
        write_flags(&c, &BTreeMap::new())?;
        return Ok(c);
    }
    Err(format!("unknown setting {id}"))
}

/// Pins (or unpins) a Roblox client setting at its current value.
fn pin(config: &Config, id: &str, on: bool) -> Result<Config> {
    let name = id.strip_prefix("client:").ok_or("only client settings can be pinned")?;
    if !on {
        return edit_config(&format!("client_pins.{name}"), None);
    }
    let xml = fs::read_to_string(client_settings_path(config)).map_err(|e| e.to_string())?;
    let s = client_settings::parse(&xml).into_iter().find(|s| s.name == name).ok_or(format!("no client setting {name}"))?;
    edit_config(&format!("client_pins.{name}"), Some(toml_edit::value(s.value)))
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out.sort();
    out
}

fn open(path: &std::path::Path) {
    let _ = Command::new("xdg-open").arg(path).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// The launcher window (plain `starlight`). Returns when the user closes it and no game is running.
pub fn run(config: &Config, settings: bool) -> Result<()> {
    AT_SETTINGS.store(settings, Relaxed);
    if let Err(e) = session::serve(&window_socket(), |m| on_main(move || told(&m))) {
        eprintln!("starlight: {}: {e}", window_socket().display());
    }
    main_window(config).show();
    unsafe { (api().gtk_main)() };
    Ok(())
}

/// The launcher window listens here: other Starlight processes show or hide it, or tell it that something changed. A development
/// build (with settings of its own) has a window of its own.
fn window_socket() -> PathBuf {
    runtime_dir().join(format!("starlight.window-{}.sock", first_config_path().file_stem().unwrap_or_default().display()))
}
/// Shows the launcher window that is open already, perhaps hidden behind a game; false if there is none.
pub fn show_open_window(settings: bool, switch: bool) -> bool {
    session::tell(&window_socket(), &json!({ "show": true, "settings": settings, "profile": switch.then(crate::profiles::active) }))
}
/// A message from another Starlight process.
fn told(m: &Value) {
    let Some(page) = APP.with(|a| a.borrow().main) else { return };
    if m["hide"] == true {
        APP.with(|a| a.borrow_mut().starting = false);
        page.hide();
    }
    let switched = m["profile"].as_str().map_or(Ok(()), crate::profiles::switch);
    if m["show"] == true {
        page.show();
        if m["settings"] == true {
            page.eval(OPEN_SETTINGS);
        }
    }
    if m["show"] == true || m["refresh"] == true {
        show_result(switched.map(|()| String::new()));
    }
}
const OPEN_SETTINGS: &str = "document.querySelector('nav [data-page=settings]').click()";

/// The settings file cannot be read: says why in a window (the loading popup's), with buttons that open the file or put
/// a copy in its place. Returns when it is closed: true if the settings were replaced.
pub fn bad_settings(error: String) -> bool {
    let quit = || unsafe { (api().gtk_main_quit)() };
    let restored = std::rc::Rc::new(std::cell::Cell::new(false));
    let done = restored.clone();
    let popup = page("Starlight", (640, 320), true, true, false, Box::new(move |page, v| {
        let show = |line: &str, detail: &str| {
            let mut buttons = vec![["open", "Open settings file"]];
            if config_path().with_extension(LAST_WORKING).exists() {
                buttons.push([LAST_WORKING, "Load last working settings"]);
            }
            buttons.extend([[DEFAULTS, "Load default settings"], ["close", "Close"]]);
            page.send(&json!({ "progress": { "heading": "Can't read the settings", "line": line, "detail": detail, "failed": true, "buttons": buttons } }));
        };
        match v["cmd"].as_str() {
            Some("ready") => {
                show("Correct the line below, or delete it to get its default back. Or load a backup: your file is kept as a copy.", &error);
                page.debug_script();
            }
            Some("open") => {
                open(&config_path());
                quit();
            }
            Some(name @ (LAST_WORKING | DEFAULTS)) => match restore_config(name) {
                Ok(()) => {
                    done.set(true);
                    quit();
                }
                Err(e) => show("The backup could not be loaded.", &e),
            },
            _ => {}
        }
    }));
    *popup.on_close.borrow_mut() = Box::new(move |_| quit());
    popup.show();
    unsafe { (api().gtk_main)() };
    restored.get()
}

/// The launcher window opens at its Settings page (`starlight settings`).
static AT_SETTINGS: AtomicBool = AtomicBool::new(false);

/// The launcher window, made on first use.
fn main_window(config: &Config) -> &'static Page {
    if let Some(m) = APP.with(|a| a.borrow().main) {
        return m;
    }
    let lite = !config.launcher.eye_candy;
    let main = page("Starlight", (980, 640), false, false, lite, Box::new(|page, v| {
        let config = match load_config() {
            Ok(c) => c,
            Err(e) => return page.send(&json!({ "error": e })),
        };
        match v["cmd"].as_str() {
            Some("ready") => {
                page.send(&json!({ "state": state(&config) }));
                if !CHECKED.swap(true, Relaxed) {
                    std::thread::spawn(|| reply(Ok(check_updates().unwrap_or_default())));
                }
                if AT_SETTINGS.swap(false, Relaxed) {
                    page.eval(OPEN_SETTINGS);
                }
                page.debug_script();
            }
            Some("set") => match set_setting(v["key"].as_str().unwrap_or_default(), &v["value"]) {
                Ok(c) => {
                    if v["key"].as_str().is_some_and(|k| k.ends_with(".icon")) {
                        crate::icons::refresh(&c);
                    }
                    page.send(&json!({ "state": state(&c) }));
                }
                Err(e) => page.send(&json!({ "error": e })),
            },
            Some("edit") if v["id"] == "studio:links" => drop(std::thread::spawn(move || {
                let on = v["value"] == "true"; // the page sends text for all but "set:"
                let done = if on { crate::studio::register() } else { crate::studio::unregister() };
                reply(done.map(|()| if on { "Place files and Studio's links open in Studio now." } else { "The earlier programs have them back." }.into()));
            })),
            Some("edit") => match apply_edit(&config, v["id"].as_str().unwrap_or_default(), &v["value"]) {
                Ok(c) => page.send(&json!({ "state": state(&c), "saved": v["id"] })),
                Err(e) => page.send(&json!({ "state": state(&config), "error": e })),
            },
            Some("effects") => match crate::effects::command(&v) {
                Ok(None) => {}
                Ok(Some(c)) => page.send(&json!({ "state": state(&c) })),
                Err(e) => page.send(&json!({ "state": state(&config), "error": e })),
            },
            Some("pin") => match pin(&config, v["id"].as_str().unwrap_or_default(), v["on"].as_bool().unwrap_or(false)) {
                Ok(c) => page.send(&json!({ "state": state(&c) })),
                Err(e) => page.send(&json!({ "error": e })),
            },
            Some("action") if v["id"] == "action:dlss" || v["id"] == "action:xess" => {
                page.send(&json!({ "busy": v["id"] }));
                let xess = v["id"] == "action:xess";
                std::thread::spawn(move || {
                    let (name, result) = if xess { ("XeSS", crate::xess::install(&|_| {})) } else { ("DLSS", crate::dlss::install(&|_| {})) };
                    on_main(move || APP.with(|a| if let Some(p) = a.borrow().main {
                        let c = load_config().unwrap_or_default();
                        match result {
                            Ok(()) => p.send(&json!({ "state": state(&c), "notice": format!("{name} ready: choose {name} as the upscaler.") })),
                            Err(e) => p.send(&json!({ "state": state(&c), "error": e })),
                        }
                    }));
                });
            }
            Some("action") if v["id"] == "action:roblox" => {
                let pending = pending(&PLAYER, |n| &n.roblox);
                if pending && !crate::profiles::games().is_empty() {
                    return page.send(&json!({ "error": "Close Roblox first: the update replaces the files it is using." }));
                }
                page.send(&json!({ "busy": "action:roblox" }));
                std::thread::spawn(move || {
                    if pending {
                        let done = install(&config).map(|()| format!("Roblox updated: {}.", PLAYER.installed().unwrap_or_default()));
                        check_updates();
                        reply(done);
                    } else {
                        reply(Ok(check_updates().unwrap_or_else(|| "Everything is up to date.".into())));
                    }
                });
            }
            Some("action") if v["id"] == "action:studio" => {
                let pending = pending(&STUDIO, |n| &n.studio);
                page.send(&json!({ "busy": "action:studio" }));
                std::thread::spawn(move || {
                    if pending {
                        let progress = |text: &str| {
                            let m = json!({ "busy": "action:studio", "text": text });
                            on_main(move || APP.with(|a| if let Some(p) = a.borrow().main { p.send(&m) }));
                        };
                        let done = crate::studio::install(Some(&progress)).map(|()| format!("{} is ready: {}.", STUDIO.name, STUDIO.installed().unwrap_or_default()));
                        check_updates();
                        reply(done);
                    } else {
                        reply(Ok(check_updates().unwrap_or_else(|| "Everything is up to date.".into())));
                    }
                });
            }
            Some("studio") => {
                let target = v["target"].as_str().map(str::to_owned);
                if let Err(e) = play(["studio".to_owned()].into_iter().chain(target)) {
                    page.send(&json!({ "error": e }));
                }
            }
            Some("action") if v["id"] == "action:starlight" => {
                let pending = starlight_pending();
                page.send(&json!({ "busy": "action:starlight" }));
                std::thread::spawn(move || match pending {
                    None => reply(Ok(check_updates().unwrap_or_else(|| "Everything is up to date.".into()))),
                    Some(version) => match update::update_starlight(&version) {
                        Err(e) => reply(Err(e)),
                        // Installed: start the new launcher in this one's place, unless a game runs or the
                        // installer had something to say (packages the new release needs).
                        Ok(warnings) => on_main(move || {
                            let _ = fs::remove_file(window_socket()); // the new one opens a window of its own
                            if warnings.is_empty() && APP.with(|a| a.borrow().games) == 0 && Command::new(user_bin().join("starlight")).spawn().is_ok() {
                                std::process::exit(0);
                            }
                            let note = warnings.iter().map(|w| format!(" {w}.")).collect::<String>();
                            show_result(Ok(format!("Starlight {version} is installed and starts the next time you open Starlight.{note}")));
                        }),
                    },
                });
            }
            Some("action") if v["id"] == "action:mtu" || v["id"] == "action:proxy" => {
                page.send(&json!({ "busy": v["id"] }));
                std::thread::spawn(move || {
                    let result = if v["id"] == "action:mtu" { mtu(&config, None).map(|m| format!("MTU {m}")) } else { proxy::test(&config.proxy) };
                    on_main(move || APP.with(|a| if let Some(p) = a.borrow().main {
                        let c = load_config().unwrap_or_default();
                        match result {
                            Ok(m) => p.send(&json!({ "state": state(&c), "notice": m })),
                            Err(e) => p.send(&json!({ "state": state(&c), "error": e })),
                        }
                    }));
                });
            }
            Some("launch") => {
                let target = v["target"].as_str().map(str::to_owned);
                if let Err(e) = client_url(target.as_deref()) {
                    return page.send(&json!({ "error": e }));
                }
                if let Err(e) = play(["launch".to_owned()].into_iter().chain(target)) {
                    page.send(&json!({ "error": e }));
                }
            }
            // Passwords take a moment of work, games a question to Roblox.
            Some("profile") => drop(std::thread::spawn(move || reply(crate::profiles::command(&v)))),
            Some("save-custom") => match customise::save(v["slot"].as_str().unwrap_or_default(), v["data"].as_str().unwrap_or_default()) {
                Ok(()) => {
                    // A picture for an icon is also the choice of it.
                    let icon = [("icon_launcher", "launcher.icon"), ("icon_game", "window.icon")].iter().find(|(slot, _)| v["slot"] == *slot);
                    let config = icon.and_then(|(_, key)| set_setting(key, &json!("own")).ok()).unwrap_or(config);
                    if icon.is_some() {
                        crate::icons::refresh(&config);
                    }
                    let notice = if v["slot"] == "icon_launcher" { "Saved." } else { "Saved. Applies the next time Roblox starts." };
                    page.send(&json!({ "state": state(&config), "notice": notice }));
                }
                Err(e) => page.send(&json!({ "error": e })),
            },
            Some("preview-custom") => page.send(&json!({ "preview": customise::preview(&current_app(), v["slot"].as_str().unwrap_or_default()) })),
            Some("clear-custom") => match customise::clear(v["slot"].as_str().unwrap_or_default()) {
                Ok(()) => page.send(&json!({ "state": state(&config) })),
                Err(e) => page.send(&json!({ "error": e })),
            },
            Some("open-mods") => {
                let _ = fs::create_dir_all(mods_dir().join("content"));
                open(&mods_dir());
            }
            Some("edit-css") => {
                let path = custom_css_path();
                if !path.exists() {
                    let _ = fs::write(&path, "/* Starlight custom CSS: loaded after the theme. Override the variables in :root\n   (colours, radius, font) or any rule, then press Reload in Settings. */\n:root {\n}\n");
                }
                open(&path);
            }
            Some("reload") => page.send(&json!({ "css": custom_css() })),
            _ => {}
        }
    }));
    *main.on_close.borrow_mut() = Box::new(|p| {
        p.hide();
        if APP.with(|a| a.borrow().games) == 0 {
            unsafe { (api().gtk_main_quit)() };
        }
    });
    APP.with(|a| a.borrow_mut().main = Some(main));
    main
}

/// The window's Play (`launch`) and Start Studio (`studio`): the game gets a process of its own, so that several can run, each with its own profile. The window
/// hides when the loading popup is up, and comes back when the last of its games has closed.
fn play(command: impl Iterator<Item = String>) -> Result<()> {
    use std::os::unix::process::CommandExt;
    if APP.with(|a| std::mem::replace(&mut a.borrow_mut().starting, true)) {
        return Ok(()); // a second click
    }
    // This very program, even when an update has replaced its file.
    let child = Command::new("/proc/self/exe").arg0("starlight").args(["--from-window", "--profile", &crate::profiles::active()]).args(command).spawn();
    let mut child = child.map_err(|e| {
        APP.with(|a| a.borrow_mut().starting = false);
        format!("start starlight: {e}")
    })?;
    APP.with(|a| a.borrow_mut().games += 1);
    std::thread::spawn(move || {
        let _ = child.wait();
        on_main(|| {
            let (main, games) = APP.with(|a| {
                let mut app = a.borrow_mut();
                app.games -= 1;
                app.starting = false;
                (app.main, app.games)
            });
            if let Some(m) = main && games == 0 {
                m.show();
            }
            show_result(Ok(String::new()));
        });
    });
    Ok(())
}

/// Sends the fresh state and the outcome of background work (a notice, or an error) to the launcher window.
fn reply(result: Result<String>) {
    on_main(move || show_result(result));
}
fn show_result(result: Result<String>) {
    APP.with(|a| if let Some(p) = a.borrow().main {
        let state = state(&load_config().unwrap_or_default());
        p.send(&json!({ "css": custom_css() })); // another profile may have its own
        match result {
            Ok(n) if n.is_empty() => p.send(&json!({ "state": state })),
            Ok(n) => p.send(&json!({ "state": state, "notice": n })),
            Err(e) => p.send(&json!({ "state": state, "error": e })),
        }
    });
}

/// A launch with the loading popup. Returns when the game exits.
pub fn launch(target: Option<&str>, opts: &RunOptions) -> Result<()> {
    start_game(target.map(str::to_owned), opts.clone());
    unsafe { (api().gtk_main)() };
    APP.with(|a| a.borrow_mut().popup.take()).map_or(Ok(()), |p| {
        // The popup is still up: the launch failed and the user closed it.
        p.destroy();
        Err("Roblox did not start".into())
    })
}

/// Shows the loading popup, which passes on what it hears.
fn loading(title: &str, from_window: bool, say: std::sync::mpsc::Sender<Value>) {
    let config = load_config().unwrap_or_default();
    let verbose = config.launcher.loading_detail == "verbose";
    let closed = say.clone();
    let popup = page(title, (460, if verbose { 300 } else { 150 }), true, verbose, !config.launcher.eye_candy, Box::new(move |page, v| {
        if v["cmd"] == "fit" {
            return unsafe { (api().gtk_window_resize)(page.window, 460, v["height"].as_i64().unwrap_or(150).clamp(150, 600) as c_int) };
        }
        let ready = v["cmd"] == "ready";
        let _ = say.send(v);
        if ready {
            page.debug_script();
        }
    }));
    unsafe { (api().gtk_window_set_keep_above)(popup.window, 1) };
    *popup.on_close.borrow_mut() = Box::new(move |p| {
        p.hide(); // the game goes on loading, unless there is a question
        let _ = closed.send(Value::Null);
    });
    APP.with(|a| a.borrow_mut().popup = Some(popup));
    popup.show();
    if from_window {
        session::tell(&window_socket(), &json!({ "hide": true }));
    }
}
fn to_popup(m: Value) {
    on_main(move || APP.with(|a| if let Some(p) = a.borrow().popup { p.send(&m) }));
}
/// Roblox shows its first picture: the popup goes.
fn first_picture(m: &Value) {
    if m["first_frame"].as_bool() == Some(true) {
        on_main(|| APP.with(|a| if let Some(p) = a.borrow_mut().popup.take() { p.destroy() }));
    }
}

/// Studio with the loading popup. Returns when Studio is closed.
pub fn studio(config: Config, target: Option<&str>, opts: &RunOptions) -> Result<()> {
    let (say, said) = std::sync::mpsc::channel();
    loading("Starting Roblox Studio", opts.from_window, say);
    let target = target.map(str::to_owned);
    std::thread::spawn(move || {
        while said.recv().is_ok_and(|v| v["cmd"] != "ready") {} // messages before this are lost
        to_popup(json!({ "progress": { "heading": "Starting Roblox Studio" } }));
        let progress = |line: &str| to_popup(json!({ "progress": { "line": line } }));
        let result = crate::studio::wait(&config, target.as_deref(), Some(&progress), std::sync::Arc::new(|m| first_picture(&m)));
        on_main(move || game_exited("Roblox Studio", result));
    });
    unsafe { (api().gtk_main)() };
    Ok(())
}

/// Shows the loading popup, settles what there is to ask in it, and starts the game on a worker thread.
fn start_game(target: Option<String>, opts: RunOptions) {
    // What the popup says back: "ready" once it has loaded, "answer" to a question; null when it is closed.
    let (say, said) = std::sync::mpsc::channel::<Value>();
    loading("Starting Roblox", opts.from_window, say);
    std::thread::spawn(move || {
        let ready = std::cell::Cell::new(false);
        let ask = |question: Value| {
            loop {
                if ready.get() {
                    to_popup(json!({ "progress": { "ask": question } }));
                }
                loop {
                    match said.recv().ok()? {
                        Value::Null => return None,
                        v if v["cmd"] == "answer" => return Some(v["value"].clone()),
                        v if v["cmd"] == "ready" => break ready.set(true), // messages before this were lost
                        _ => {}
                    }
                }
            }
        };
        let result = settle(target.as_deref(), &opts, &ask).and_then(|login| {
            let Some(login) = login else { return Ok(()) };
            let config = load_config()?; // of the profile it is now
            let level = config.launcher.loading_detail.clone();
            to_popup(json!({ "css": custom_css(), "look": { "verbose": level == "verbose", "lite": !config.launcher.eye_candy }, "progress": { "heading": "Starting Roblox" } }));
            on_main(|| tray(true));
            let progress = |line: &str, detail: &str| {
                let mut m = json!({});
                if level != "low" {
                    m["line"] = json!(format!("{line}…"));
                }
                if level == "verbose" && !detail.is_empty() {
                    m["detail"] = json!(detail);
                }
                to_popup(json!({ "progress": m }));
            };
            let mut target = target;
            loop {
                let cmd = prepare_launch(&config, target.as_deref(), &opts, &login, &progress)?;
                progress("Loading Roblox", "waiting for Roblox's first frame");
                let next = run_game(&config, cmd, std::sync::Arc::new(|m: Value| {
                    if std::env::var_os("STARLIGHT_DEBUG_GUI").is_some() {
                        eprintln!("starlight: from runtime {m}");
                    }
                    if m["effects_key"].as_bool() == Some(true) {
                        session::tell(&window_socket(), &json!({ "refresh": true })); // the Effects page shows the profile now in use
                    }
                    first_picture(&m);
                }))?;
                match next {
                    Some(link) => target = Some(link), // the player took a rejoin offer: launch again
                    None => return Ok(()),
                }
            }
        });
        on_main(move || game_exited("Roblox", result));
    });
}

/// Says something in a small window of its own; closing it quits.
fn notice(heading: &'static str, line: String) {
    let window = page("Starlight", (460, 170), true, false, false, Box::new(move |page, v| {
        if v["cmd"] == "ready" {
            page.send(&json!({ "progress": { "heading": heading, "line": line, "failed": true } }));
            page.debug_script();
        }
    }));
    *window.on_close.borrow_mut() = Box::new(|p| {
        p.hide();
        unsafe { (api().gtk_main_quit)() };
    });
    window.show();
}

/// The game is over, or never started: a failure is shown first.
fn game_exited(name: &str, result: Result<()>) {
    tray(false);
    let quit = || unsafe { (api().gtk_main_quit)() };
    let popup = APP.with(|a| a.borrow().popup);
    match (result, popup) {
        (Err(e), Some(p)) if p.visible() => {
            // The popup stays until closed.
            *p.on_close.borrow_mut() = Box::new(move |_| quit());
            let heading = if e.starts_with(OVER_CAP) { "Memory cap reached".into() } else { format!("Couldn't start {name}") };
            p.send(&json!({ "progress": { "heading": heading, "line": e, "failed": true } }));
            return;
        }
        (Err(e), _) if e.starts_with(OVER_CAP) => {
            eprintln!("starlight: {e}");
            return notice("Memory cap reached", e);
        }
        (Err(e), _) if e.starts_with(crate::studio::STOPPED) => {
            eprintln!("starlight: {e}");
            return notice("Roblox Studio stopped", e);
        }
        (Err(e), _) => eprintln!("starlight: {e}"),
        (Ok(()), Some(p)) => p.destroy(),
        _ => {}
    }
    APP.with(|a| a.borrow_mut().popup = None);
    quit();
}

// ---- tray ---------------------------------------------------------------------------------------

/// The KDE tray icon while a game runs (libayatana-appindicator3, StatusNotifierItem; dlopen'd, optional).
fn tray(show: bool) {
    struct Tray {
        indicator: G,
        set_status: unsafe extern "C" fn(G, c_int),
    }
    thread_local! {
        static TRAY: Option<Tray> = make_tray();
    }
    fn make_tray() -> Option<Tray> {
        unsafe {
            let lib = [c"libayatana-appindicator3.so.1", c"libappindicator3.so.1"].iter().map(|n| libc::dlopen(n.as_ptr(), libc::RTLD_NOW)).find(|l| !l.is_null())?;
            let f = |name: &CStr| {
                let p = libc::dlsym(lib, name.as_ptr());
                (!p.is_null()).then_some(p)
            };
            let new: unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> G = std::mem::transmute(f(c"app_indicator_new")?);
            let set_status: unsafe extern "C" fn(G, c_int) = std::mem::transmute(f(c"app_indicator_set_status")?);
            let set_menu: unsafe extern "C" fn(G, G) = std::mem::transmute(f(c"app_indicator_set_menu")?);
            let set_theme_path: unsafe extern "C" fn(G, *const c_char) = std::mem::transmute(f(c"app_indicator_set_icon_theme_path")?);
            let set_title: unsafe extern "C" fn(G, *const c_char) = std::mem::transmute(f(c"app_indicator_set_title")?);
            let store = crate::profiles::load().unwrap_or_default();
            let name = if store.profiles.len() > 1 { format!(" ({})", store.name(&crate::profiles::active())) } else { String::new() };
            let [icon, _] = crate::icons::install(&load_config().unwrap_or_default());
            let icons = CString::new(icon.parent()?.display().to_string()).ok()?;
            let icon = CString::new(icon.file_stem()?.to_str()?).ok()?;
            let indicator = new(c"starlight".as_ptr(), icon.as_ptr(), 0); // application status
            set_theme_path(indicator, icons.as_ptr());
            let title = CString::new(format!("Starlight{name}")).ok()?;
            set_title(indicator, title.as_ptr());
            let a = api();
            let menu = (a.gtk_menu_new)();
            let quit = CString::new(format!("Quit Roblox{name}")).ok()?;
            for (label, action) in [(c"Open Starlight", tray_open as *const c_void), (quit.as_c_str(), tray_quit as *const c_void)] {
                let item = (a.gtk_menu_item_new_with_label)(label.as_ptr());
                (a.g_signal_connect_data)(item, c"activate".as_ptr(), action, std::ptr::null_mut(), std::ptr::null(), 0);
                (a.gtk_menu_shell_append)(menu, item);
            }
            (a.gtk_widget_show_all)(menu);
            set_menu(indicator, menu);
            Some(Tray { indicator, set_status })
        }
    }
    TRAY.with(|t| if let Some(t) = t { unsafe { (t.set_status)(t.indicator, show as c_int) } }); // passive 0, active 1
}

extern "C" fn tray_open(_item: G, _data: *mut c_void) {
    use std::os::unix::process::CommandExt;
    if !show_open_window(false, false) {
        let _ = Command::new("/proc/self/exe").arg0("starlight").args(["--profile", &crate::profiles::active()]).spawn();
    }
}
extern "C" fn tray_quit(_item: G, _data: *mut c_void) {
    if let Some(c) = session::ACTIVE.lock().unwrap().as_ref() {
        c.send(&json!({ "quit": true }));
    }
}

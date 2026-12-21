//! WKWebView on WebKitGTK (webkit2gtk-4.1, loaded with dlopen so it stays optional).
//!
//! Each WKWebView owns a WebKitWebView in its own GTK top-level window: GTK cannot draw into
//! the SDL/GL window. The GTK window is shown while the WKWebView sits in an NSWindow and is
//! not hidden, and GTK's main context is pumped from our run loop (`pump`). Navigation and UI
//! delegates get the WebKit callbacks Roblox implements; page scripts reach native code through
//! `window.webkit.messageHandlers.<name>.postMessage(...)`, as on macOS.

use super::*;
use crate::objc::foundation::{block_data, block_invoke, rust_block};
use crate::objc::web::{from_json, request};
use std::ffi::{CStr, c_char, c_int, c_void};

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
        eprintln!("starlight-rt: webview: missing {}", name.trim_end_matches('\0'));
        None
    } else {
        Some(p)
    }
}

api! {
    gtk_init_check: fn(*mut c_int, *mut c_void) -> c_int;
    gtk_window_new: fn(c_int) -> G;
    gtk_window_set_title: fn(G, *const c_char);
    gtk_window_set_default_size: fn(G, c_int, c_int);
    gtk_window_present: fn(G);
    gtk_container_add: fn(G, G);
    gtk_widget_show_all: fn(G);
    gtk_widget_hide: fn(G);
    gtk_widget_destroy: fn(G);
    gtk_window_close: fn(G);
    g_signal_connect_data: fn(G, *const c_char, *const c_void, *mut c_void, *const c_void, c_int) -> u64;
    g_main_context_iteration: fn(G, c_int) -> c_int;
    g_object_ref: fn(G) -> G;
    g_object_unref: fn(G);
    g_free: fn(*mut c_void);
    webkit_user_content_manager_new: fn() -> G;
    webkit_user_content_manager_register_script_message_handler: fn(G, *const c_char) -> c_int;
    webkit_user_content_manager_unregister_script_message_handler: fn(G, *const c_char);
    webkit_web_view_new_with_user_content_manager: fn(G) -> G;
    webkit_web_view_get_settings: fn(G) -> G;
    webkit_settings_set_user_agent: fn(G, *const c_char);
    webkit_web_view_load_request: fn(G, G);
    webkit_uri_request_new: fn(*const c_char) -> G;
    webkit_uri_request_get_uri: fn(G) -> *const c_char;
    webkit_uri_request_get_http_headers: fn(G) -> G;
    soup_message_headers_append: fn(G, *const c_char, *const c_char);
    webkit_web_view_go_back: fn(G);
    webkit_web_view_go_forward: fn(G);
    webkit_web_view_reload: fn(G);
    webkit_web_view_stop_loading: fn(G);
    webkit_web_view_can_go_back: fn(G) -> c_int;
    webkit_web_view_can_go_forward: fn(G) -> c_int;
    webkit_web_view_is_loading: fn(G) -> c_int;
    webkit_web_view_get_uri: fn(G) -> *const c_char;
    webkit_web_view_get_title: fn(G) -> *const c_char;
    webkit_javascript_result_get_js_value: fn(G) -> G;
    jsc_value_is_string: fn(G) -> c_int;
    jsc_value_to_string: fn(G) -> *mut c_char;
    jsc_value_to_json: fn(G, u32) -> *mut c_char;
    webkit_navigation_policy_decision_get_navigation_action: fn(G) -> G;
    webkit_navigation_action_get_request: fn(G) -> G;
    webkit_navigation_action_get_navigation_type: fn(G) -> c_int;
    webkit_policy_decision_use: fn(G);
    webkit_policy_decision_ignore: fn(G);
    webkit_web_view_evaluate_javascript: fn(G, *const c_char, isize, *const c_char, *const c_char, G, G, G);
}

static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();

/// Loads WebKitGTK and initialises GTK on first use (main thread only).
fn api() -> Option<&'static Api> {
    API.get_or_init(|| unsafe {
        // NVIDIA's driver often shows a blank page with WebKit's DMA-BUF renderer. Without
        // compositing mode, WebKit's UI process (ours) creates no GL contexts of its own.
        libc::setenv(c"WEBKIT_DISABLE_DMABUF_RENDERER".as_ptr(), c"1".as_ptr(), 0);
        libc::setenv(c"WEBKIT_DISABLE_COMPOSITING_MODE".as_ptr(), c"1".as_ptr(), 0);
        if libc::dlopen(c"libwebkit2gtk-4.1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() {
            eprintln!("starlight-rt: webview: WebKitGTK (webkit2gtk-4.1) not found; web pages will not show");
            return None;
        }
        let api = load_api()?;
        if (api.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            eprintln!("starlight-rt: webview: gtk_init failed");
            return None;
        }
        Some(api)
    })
    .as_ref()
}
fn connect(api: &Api, obj: G, signal: &CStr, handler: *const (), data: usize) {
    unsafe { (api.g_signal_connect_data)(obj, signal.as_ptr(), handler.cast(), data as *mut c_void, std::ptr::null(), 0) };
}
fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}
fn c(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s.replace('\0', "")).unwrap()
}

// ---- configuration objects -----------------------------------------------------------------

struct Config {
    controller: Id,
    preferences: Id,
    app_name: String,
}
impl Drop for Config {
    fn drop(&mut self) {
        release(self.controller);
        release(self.preferences);
    }
}
fn config(this: Id) -> &'static mut Config {
    if state::<Config>(this).is_none() {
        set_state(this, Config { controller: new_of("WKUserContentController"), preferences: new_of("WKPreferences"), app_name: String::new() });
    }
    state::<Config>(this).unwrap()
}
extern "C" fn config_controller(this: Id, _: Sel) -> Id {
    config(this).controller
}
extern "C" fn config_preferences(this: Id, _: Sel) -> Id {
    config(this).preferences
}
extern "C" fn config_set_app_name(this: Id, _: Sel, name: Id) {
    config(this).app_name = string(name);
}
extern "C" fn config_app_name(this: Id, _: Sel) -> Id {
    s(&config(this).app_name)
}

/// Script message handlers by name (retained, as WebKit does), and the GTK manager once a
/// web view uses this controller.
struct Controller {
    handlers: Vec<(String, Id)>,
    manager: G,
    view: Id,
}
fn controller(this: Id) -> &'static mut Controller {
    if state::<Controller>(this).is_none() {
        set_state(this, Controller { handlers: Vec::new(), manager: std::ptr::null_mut(), view: 0 });
    }
    state::<Controller>(this).unwrap()
}
/// Data for one "script-message-received::<name>" connection (leaked: lives as long as the manager).
struct HandlerRef {
    controller: Id,
    name: String,
}
fn register(api: &Api, ctl: Id, name: &str) {
    let manager = controller(ctl).manager;
    if manager.is_null() {
        return;
    }
    let cname = c(name);
    unsafe { (api.webkit_user_content_manager_register_script_message_handler)(manager, cname.as_ptr()) };
    let signal = c(&format!("script-message-received::{name}"));
    let data = Box::into_raw(Box::new(HandlerRef { controller: ctl, name: name.into() }));
    connect(api, manager, &signal, on_script_message as *const (), data as usize);
}
extern "C" fn controller_add_handler(this: Id, _: Sel, handler: Id, name: Id) {
    let name = string(name);
    let ctl = controller(this);
    ctl.handlers.retain(|(n, h)| if *n == name { release(*h); false } else { true });
    ctl.handlers.push((name.clone(), retain(handler)));
    if let Some(api) = api() {
        register(api, this, &name);
    }
}
extern "C" fn controller_remove_handler(this: Id, _: Sel, name: Id) {
    let name = string(name);
    let ctl = controller(this);
    ctl.handlers.retain(|(n, h)| if *n == name { release(*h); false } else { true });
    if let (Some(api), false) = (api(), ctl.manager.is_null()) {
        let cname = c(&name);
        unsafe { (api.webkit_user_content_manager_unregister_script_message_handler)(ctl.manager, cname.as_ptr()) };
    }
}
extern "C" fn ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn ignore2(_this: Id, _: Sel, _a: usize, _b: usize) {}

/// WKScriptMessage, WKNavigationAction and WKFrameInfo share one record.
struct Record {
    name: String,
    body: Id,
    request: Id,
    view: Id,
    main_frame: bool,
    target_frame: bool,
    navigation_type: isize,
}
impl Drop for Record {
    fn drop(&mut self) {
        release(self.body);
        release(self.request);
    }
}
fn record(class: &str, r: Record) -> Id {
    let o = new_of(class);
    set_state(o, r);
    autorelease(o)
}
fn rec(this: Id) -> Option<&'static mut Record> {
    state::<Record>(this)
}
extern "C" fn rec_name(this: Id, _: Sel) -> Id {
    s(&rec(this).map_or(String::new(), |r| r.name.clone()))
}
extern "C" fn rec_body(this: Id, _: Sel) -> Id {
    rec(this).map_or(0, |r| r.body)
}
extern "C" fn rec_request(this: Id, _: Sel) -> Id {
    rec(this).map_or(0, |r| r.request)
}
extern "C" fn rec_view(this: Id, _: Sel) -> Id {
    rec(this).map_or(0, |r| r.view)
}
extern "C" fn rec_main_frame(this: Id, _: Sel) -> bool {
    rec(this).is_some_and(|r| r.main_frame)
}
extern "C" fn rec_navigation_type(this: Id, _: Sel) -> isize {
    rec(this).map_or(-1, |r| r.navigation_type)
}
fn frame_info(request: Id) -> Id {
    record("WKFrameInfo", Record { name: String::new(), body: 0, request: retain(request), view: 0, main_frame: true, target_frame: true, navigation_type: 0 })
}
extern "C" fn rec_target_frame(this: Id, _: Sel) -> Id {
    match rec(this) {
        Some(r) if r.target_frame => frame_info(r.request),
        _ => 0,
    }
}
extern "C" fn rec_source_frame(this: Id, _: Sel) -> Id {
    frame_info(rec(this).map_or(0, |r| r.request))
}

// ---- WKWebView ------------------------------------------------------------------------------

struct Web {
    view: G,
    window: G,
    config: Id,
    navigation_delegate: Id,
    ui_delegate: Id,
    shown: bool,
    forced: bool,
    /// The user closed the GTK window: stay hidden until the page reloads or leaves its window
    /// (Roblox's close handler may keep the view in place).
    dismissed: bool,
}
/// GTK windows of freed web views, destroyed at the start of the next pump.
static DOOMED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
// ponytail: main-thread-only registry behind a Mutex; one entry per live WKWebView.
static WEBS: Mutex<Vec<(Id, usize)>> = Mutex::new(Vec::new());

fn web(this: Id) -> Option<&'static mut Web> {
    let p = WEBS.lock().unwrap().iter().find(|w| w.0 == this).map(|w| w.1)?;
    Some(unsafe { &mut *(p as *mut Web) })
}

extern "C" fn web_init(this: Id, _: Sel, frame: Rect, configuration: Id) -> Id {
    view_init_frame(this, sel("initWithFrame:"), frame);
    let configuration = if configuration == 0 { new_of("WKWebViewConfiguration") } else { retain(configuration) };
    let mut w = Web { view: std::ptr::null_mut(), window: std::ptr::null_mut(), config: configuration, navigation_delegate: 0, ui_delegate: 0, shown: false, forced: false, dismissed: false };
    if let Some(api) = api() {
        let ctl_obj = config(configuration).controller;
        let ctl = controller(ctl_obj);
        ctl.view = this;
        let fresh = ctl.manager.is_null();
        if fresh {
            ctl.manager = unsafe { (api.webkit_user_content_manager_new)() };
        }
        unsafe {
            w.view = (api.webkit_web_view_new_with_user_content_manager)(ctl.manager);
            set_user_agent(api, w.view, &config(configuration).app_name);
            w.window = (api.gtk_window_new)(0);
            let size = if frame.size.w >= 320.0 && frame.size.h >= 240.0 { frame.size } else { Size { w: 1000.0, h: 700.0 } };
            (api.gtk_window_set_default_size)(w.window, size.w as c_int, size.h as c_int);
            (api.gtk_window_set_title)(w.window, c"Roblox".as_ptr());
            (api.gtk_container_add)(w.window, w.view);
        }
        if fresh {
            for (name, _) in controller(ctl_obj).handlers.clone() {
                register(api, ctl_obj, &name);
            }
        }
        connect(api, w.view, c"load-changed", on_load_changed as *const (), this);
        connect(api, w.view, c"load-failed", on_load_failed as *const (), this);
        connect(api, w.view, c"decide-policy", on_decide_policy as *const (), this);
        connect(api, w.view, c"create", on_create as *const (), this);
        connect(api, w.view, c"close", on_close as *const (), this);
        connect(api, w.view, c"notify::title", on_title as *const (), this);
        connect(api, w.window, c"delete-event", on_delete as *const (), this);
    }
    WEBS.lock().unwrap().push((this, Box::into_raw(Box::new(w)) as usize));
    super::gl::restore_current();
    this
}
/// WebKitGTK accepts only RFC 9110 product tokens ("name/version", comments in parentheses)
/// where Apple's WebKit takes any app name. Roblox's "Roblox/DarwinRobloxApp/0.588..." has two
/// slashes: split such a word into two products ("Roblox DarwinRobloxApp/0.588..."), and turn
/// anything outside visible ASCII into spaces.
fn valid_product_list(name: &str) -> String {
    let clean: String = name.chars().map(|ch| if (' '..='~').contains(&ch) { ch } else { ' ' }).collect();
    let mut depth = 0;
    let mut out = String::new();
    for word in clean.split(' ').filter(|w| !w.is_empty()) {
        let outside = depth == 0 && !word.starts_with('(');
        depth += word.matches('(').count() as i32 - word.matches(')').count() as i32;
        if !out.is_empty() {
            out.push(' ');
        }
        if outside && word.matches('/').count() > 1 {
            out += &word.replacen('/', " ", 1);
        } else {
            out += word;
        }
    }
    out
}
/// As WKWebView builds it: Safari's Mac user agent with the app name appended.
fn set_user_agent(api: &Api, view: G, app_name: &str) {
    let base = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)";
    let app_name = valid_product_list(app_name);
    let ua = if app_name.is_empty() { base.to_owned() } else { format!("{base} {app_name}") };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: user agent {ua:?}");
    }
    let cua = c(&ua);
    unsafe { (api.webkit_settings_set_user_agent)((api.webkit_web_view_get_settings)(view), cua.as_ptr()) };
}
extern "C" fn web_set_app_name(this: Id, _: Sel, name: Id) {
    if let (Some(w), Some((api, view))) = (web(this), gview(this)) {
        config(w.config).app_name = string(name);
        set_user_agent(api, view, &config(w.config).app_name);
    }
}
extern "C" fn web_dealloc(this: Id, _: Sel) {
    let entry = {
        let mut webs = WEBS.lock().unwrap();
        webs.iter().position(|w| w.0 == this).map(|i| webs.remove(i))
    };
    if let Some((_, p)) = entry {
        let w = unsafe { Box::from_raw(p as *mut Web) };
        // Destroy the GTK window from the next pump, never from inside one of its own signals
        // (Roblox frees the view from the close button handler, during "delete-event").
        if let (Some(api), false) = (api(), w.window.is_null()) {
            unsafe { (api.gtk_widget_hide)(w.window) };
            DOOMED.lock().unwrap().push(w.window as usize);
        }
        release(w.config);
    }
    dispose(this);
}
extern "C" fn web_configuration(this: Id, _: Sel) -> Id {
    web(this).map_or(0, |w| w.config)
}
extern "C" fn web_navigation_delegate(this: Id, _: Sel) -> Id {
    web(this).map_or(0, |w| w.navigation_delegate)
}
extern "C" fn web_set_navigation_delegate(this: Id, _: Sel, d: Id) {
    if let Some(w) = web(this) {
        w.navigation_delegate = d;
    }
}
extern "C" fn web_ui_delegate(this: Id, _: Sel) -> Id {
    web(this).map_or(0, |w| w.ui_delegate)
}
extern "C" fn web_set_ui_delegate(this: Id, _: Sel, d: Id) {
    if let Some(w) = web(this) {
        w.ui_delegate = d;
    }
}
/// The WebKitWebView, when WebKitGTK is present.
fn gview(this: Id) -> Option<(&'static Api, G)> {
    let w = web(this)?;
    (!w.view.is_null()).then(|| (api().unwrap(), w.view))
}
extern "C" fn web_load_request(this: Id, _: Sel, req: Id) -> Id {
    let Some(r) = request(req) else { return 0 };
    if let Some(w) = web(this) {
        w.dismissed = false; // a new page shows the window again
    }
    let url = string(msg0(r.url, sel("absoluteString")));
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: load {url}");
    }
    match gview(this) {
        Some((api, view)) => unsafe {
            let curl = c(&url);
            let request = (api.webkit_uri_request_new)(curl.as_ptr());
            let headers = (api.webkit_uri_request_get_http_headers)(request);
            if !headers.is_null() {
                for (k, v) in &r.headers {
                    let (ck, cv) = (c(k), c(v));
                    (api.soup_message_headers_append)(headers, ck.as_ptr(), cv.as_ptr());
                }
            }
            (api.webkit_web_view_load_request)(view, request);
            (api.g_object_unref)(request);
        },
        None => eprintln!("starlight-rt: webview: cannot show {url} (no WebKitGTK)"),
    }
    super::gl::restore_current();
    autorelease(new_of("WKNavigation"))
}
macro_rules! view_call {
    ($($name:ident => $f:ident;)*) => {$(
        extern "C" fn $name(this: Id, _: Sel) {
            if let Some((api, view)) = gview(this) {
                unsafe { (api.$f)(view) };
            }
        }
    )*};
}
view_call! {
    web_go_back => webkit_web_view_go_back;
    web_go_forward => webkit_web_view_go_forward;
    web_reload => webkit_web_view_reload;
    web_stop => webkit_web_view_stop_loading;
}
extern "C" fn web_can_go_back(this: Id, _: Sel) -> bool {
    gview(this).is_some_and(|(api, v)| unsafe { (api.webkit_web_view_can_go_back)(v) } != 0)
}
extern "C" fn web_can_go_forward(this: Id, _: Sel) -> bool {
    gview(this).is_some_and(|(api, v)| unsafe { (api.webkit_web_view_can_go_forward)(v) } != 0)
}
extern "C" fn web_is_loading(this: Id, _: Sel) -> bool {
    gview(this).is_some_and(|(api, v)| unsafe { (api.webkit_web_view_is_loading)(v) } != 0)
}
extern "C" fn web_title(this: Id, _: Sel) -> Id {
    s(&gview(this).map_or(String::new(), |(api, v)| text(unsafe { (api.webkit_web_view_get_title)(v) })))
}
extern "C" fn web_url(this: Id, _: Sel) -> Id {
    let uri = gview(this).map_or(String::new(), |(api, v)| text(unsafe { (api.webkit_web_view_get_uri)(v) }));
    if uri.is_empty() {
        return 0;
    }
    msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(&uri))
}

/// The GTK window follows the WKWebView: shown while it is in a window and not hidden.
fn should_show(this: Id) -> bool {
    let mut v = this;
    while v != 0 {
        let Some(st) = view_state(v) else { break };
        if st.hidden {
            return false;
        }
        v = st.superview;
    }
    view_state(this).is_some_and(|st| st.window != 0)
}

/// Whether a web window is on screen.
pub fn any_shown() -> bool {
    WEBS.lock().unwrap().iter().any(|&(_, p)| unsafe { (*(p as *const Web)).shown })
}

/// Runs pending GTK work and shows or hides web windows. Returns whether any web view lives
/// (the run loop then keeps its waits short).
pub fn pump() -> bool {
    let Some(Some(api)) = API.get() else { return false };
    for window in std::mem::take(&mut *DOOMED.lock().unwrap()) {
        unsafe { (api.gtk_widget_destroy)(window as G) };
    }
    let webs: Vec<(Id, usize)> = WEBS.lock().unwrap().clone();
    let mut toggled = false;
    for (this, p) in &webs {
        let w = unsafe { &mut *(*p as *mut Web) };
        let wanted = w.forced || should_show(*this);
        if !wanted {
            w.dismissed = false;
        }
        let show = wanted && !w.dismissed;
        if show != w.shown && !w.window.is_null() {
            w.shown = show;
            toggled = true;
            unsafe {
                if show {
                    (api.gtk_widget_show_all)(w.window);
                    (api.gtk_window_present)(w.window);
                } else {
                    (api.gtk_widget_hide)(w.window);
                }
            }
        }
    }
    // STARLIGHT_DEBUG_WEBVIEW_CLOSE=S: close every web window S seconds after it appears, as if
    // the user pressed its close button (debug aid).
    if cfg!(feature = "dev") && let Some(after) = std::env::var("STARLIGHT_DEBUG_WEBVIEW_CLOSE").ok().and_then(|v| v.parse::<f64>().ok()) {
        static SHOWN_AT: Mutex<Vec<(Id, f64)>> = Mutex::new(Vec::new());
        let now = super::runloop::now();
        let mut close = Vec::new();
        {
            let mut at = SHOWN_AT.lock().unwrap();
            for &(this, p) in &webs {
                let w = unsafe { &*(p as *const Web) };
                match at.iter().position(|e| e.0 == this) {
                    _ if !w.shown => at.retain(|e| e.0 != this),
                    None => at.push((this, now)),
                    Some(i) if now - at[i].1 >= after => {
                        at.remove(i);
                        close.push(w.window as usize);
                    }
                    Some(_) => {}
                }
            }
        }
        for window in close {
            eprintln!("starlight-rt: webview: debug close");
            unsafe { (api.gtk_window_close)(window as G) }; // may free the view: nothing above is used after
        }
    }
    let mut worked = false;
    for _ in 0..64 {
        if unsafe { (api.g_main_context_iteration)(std::ptr::null_mut(), 0) } == 0 {
            break;
        }
        worked = true;
    }
    if worked || toggled {
        super::gl::restore_current(); // GTK may have left its GL context current on this thread
    }
    !webs.is_empty()
}

// ---- WebKitGTK signals ----------------------------------------------------------------------

fn delegate_call(target: Id, selector: &str, args: &[usize]) -> bool {
    if target == 0 || !responds(isa(target), sel(selector)) {
        return false;
    }
    let pool = pool_push();
    msg_n(target, sel(selector), args);
    pool_pop(pool);
    true
}

extern "C" fn on_load_changed(_view: G, event: u32, this: usize) {
    let Some(w) = web(this) else { return };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: load event {event}");
    }
    let selector = match event {
        0 => "webView:didStartProvisionalNavigation:",
        1 => "webView:didReceiveServerRedirectForProvisionalNavigation:",
        2 => "webView:didCommitNavigation:",
        _ => "webView:didFinishNavigation:",
    };
    let navigation = new_of("WKNavigation");
    delegate_call(w.navigation_delegate, selector, &[this, navigation]);
    release(navigation);
    // STARLIGHT_DEBUG_WEBVIEW_JS: run a script once a page finishes loading (debug aid, e.g.
    // to click a link without a person at the web window).
    if event == 3
        && cfg!(feature = "dev")
        && let (Ok(js), Some((api, view))) = (std::env::var("STARLIGHT_DEBUG_WEBVIEW_JS"), gview(this))
    {
        if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
            eprintln!("starlight-rt: webview: running debug script");
        }
        let script = c(&js);
        let n = std::ptr::null_mut();
        unsafe { (api.webkit_web_view_evaluate_javascript)(view, script.as_ptr(), -1, std::ptr::null(), std::ptr::null(), n, n, n) };
    }
}
#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}
extern "C" fn on_load_failed(_view: G, event: u32, uri: *const c_char, error: *const GError, this: usize) -> c_int {
    let Some(w) = web(this) else { return 0 };
    let (code, message) = if error.is_null() { (0, String::new()) } else { unsafe { ((*error).code, text((*error).message)) } };
    eprintln!("starlight-rt: webview: failed to load {}: {message}", text(uri));
    let pool = pool_push();
    let info = crate::objc::collections::dictionary_from(&[(s("NSLocalizedDescription"), s(&message))], "NSDictionary");
    let err = msg_n(class_named("NSError").unwrap() as Id, sel("errorWithDomain:code:userInfo:"), &[s("WebKitErrorDomain"), code as usize, info]);
    release(info);
    let selector = if event < 2 { "webView:didFailProvisionalNavigation:withError:" } else { "webView:didFailNavigation:withError:" };
    let navigation = autorelease(new_of("WKNavigation"));
    delegate_call(w.navigation_delegate, selector, &[this, navigation, err]);
    pool_pop(pool);
    0
}

/// WKNavigationActionPolicy: 0 cancel, 1 allow (2, download, is treated as cancel).
extern "C" fn decision_invoke(block: Id, policy: isize) {
    let decision = std::mem::replace(block_data(block), 0) as G;
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: decision {}", if policy == 1 { "allow" } else { "cancel" });
    }
    let Some(Some(api)) = API.get() else { return };
    if decision.is_null() {
        return;
    }
    unsafe {
        if policy == 1 { (api.webkit_policy_decision_use)(decision) } else { (api.webkit_policy_decision_ignore)(decision) }
        (api.g_object_unref)(decision);
    }
}
extern "C" fn on_decide_policy(_view: G, decision: G, kind: c_int, this: usize) -> c_int {
    const SELECTOR: &str = "webView:decidePolicyForNavigationAction:decisionHandler:";
    let (Some(w), Some(Some(api))) = (web(this), API.get()) else { return 0 };
    let delegate = w.navigation_delegate;
    if kind == 2 || delegate == 0 || !responds(isa(delegate), sel(SELECTOR)) {
        return 0;
    }
    let pool = pool_push();
    let (uri, navigation_type) = unsafe {
        let action = (api.webkit_navigation_policy_decision_get_navigation_action)(decision);
        let uri = text((api.webkit_uri_request_get_uri)((api.webkit_navigation_action_get_request)(action)));
        // WebKitGTK: link, form, back/forward, reload, resubmit, other; WebKit's other is -1.
        let t = (api.webkit_navigation_action_get_navigation_type)(action);
        (uri, if (0..=4).contains(&t) { t as isize } else { -1 })
    };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: decide {} {uri} (type {navigation_type})", if kind == 0 { "navigation" } else { "new window" });
    }
    let url = msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(&uri));
    let req = msg1(class_named("NSURLRequest").unwrap() as Id, sel("requestWithURL:"), url);
    let action = record("WKNavigationAction", Record { name: String::new(), body: 0, request: retain(req), view: this, main_frame: true, target_frame: kind == 0, navigation_type });
    let block = rust_block(decision_invoke as *const () as usize, unsafe { (api.g_object_ref)(decision) } as usize);
    msg_n(delegate, sel(SELECTOR), &[this, action, block]);
    release(block);
    pool_pop(pool);
    1
}
/// A page opening a new window: load it in this view instead.
extern "C" fn on_create(view: G, action: G, _this: usize) -> G {
    if let Some(Some(api)) = API.get() {
        unsafe { (api.webkit_web_view_load_request)(view, (api.webkit_navigation_action_get_request)(action)) };
    }
    std::ptr::null_mut()
}
extern "C" fn on_close(_view: G, this: usize) {
    if let Some(w) = web(this) {
        delegate_call(w.ui_delegate, "webViewDidClose:", &[this]);
    }
}
extern "C" fn on_title(view: G, _spec: G, this: usize) {
    let (Some(w), Some(Some(api))) = (web(this), API.get()) else { return };
    unsafe {
        let title = (api.webkit_web_view_get_title)(view);
        if !title.is_null() && *title != 0 {
            (api.gtk_window_set_title)(w.window, title);
        }
    }
}
/// The user closed the web window: hide it and press the page's own close button.
extern "C" fn on_delete(window: G, _event: G, this: usize) -> c_int {
    if let Some(Some(api)) = API.get() {
        unsafe { (api.gtk_widget_hide)(window) };
    }
    if let Some(w) = web(this) {
        w.shown = false;
        w.forced = false;
        w.dismissed = true;
        // Press the in-app browser's own close button (Roblox's controller is the delegate).
        if !delegate_call(w.navigation_delegate, "closeButtonAction:", &[0])
            && !delegate_call(w.navigation_delegate, "closeWebViewClicked", &[])
        {
            delegate_call(w.ui_delegate, "webViewDidClose:", &[this]);
        }
    }
    1
}
extern "C" fn on_script_message(_manager: G, result: G, data: *const HandlerRef) {
    let Some(Some(api)) = API.get() else { return };
    let h = unsafe { &*data };
    let ctl = controller(h.controller);
    let Some(&(_, handler)) = ctl.handlers.iter().find(|(n, _)| *n == h.name) else { return };
    let body = unsafe {
        let value = (api.webkit_javascript_result_get_js_value)(result);
        if (api.jsc_value_is_string)(value) != 0 {
            let p = (api.jsc_value_to_string)(value);
            let b = crate::objc::foundation::nsstring(&text(p));
            (api.g_free)(p.cast());
            b
        } else {
            let p = (api.jsc_value_to_json)(value, 0);
            let json = text(p);
            (api.g_free)(p.cast());
            serde_json::from_str(&json).map_or(0, |v| from_json(&v, false))
        }
    };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: message to {}: {:?}", h.name, crate::objc::web::to_json(body));
    }
    let pool = pool_push();
    let message = record("WKScriptMessage", Record { name: h.name.clone(), body, request: 0, view: ctl.view, main_frame: true, target_frame: true, navigation_type: 0 });
    msg_n(handler, sel("userContentController:didReceiveScriptMessage:"), &[h.controller, message]);
    pool_pop(pool);
}

// ---- animation odds and ends the web view controller uses -----------------------------------

/// +runAnimationGroup:completionHandler:: changes apply at once, then the completion runs.
extern "C" fn animation_run_group(_cls: Id, _: Sel, changes: Id, completion: Id) {
    let context = animation_current(0, sel("currentContext"));
    for (block, args) in [(changes, context), (completion, 0)] {
        if block != 0 {
            let f: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(block_invoke(block)) };
            f(block, args);
        }
    }
}
extern "C" fn animation_current(_cls: Id, _: Sel) -> Id {
    static CONTEXT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CONTEXT.get_or_init(|| {
        let c = new_of("NSAnimationContext");
        unsafe { (*header(c)).refs.store(isize::MAX / 2, Relaxed) };
        c
    })
}
extern "C" fn timing_function(_cls: Id, _: Sel, _name: Id) -> Id {
    autorelease(new_of("CAMediaTimingFunction"))
}
extern "C" fn view_animator(this: Id, _: Sel) -> Id {
    this
}
extern "C" fn view_alpha(_this: Id, _: Sel) -> f64 {
    1.0
}
extern "C" fn set_duration(_this: Id, _: Sel, _d: f64) {}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    let object = class_named("NSObject");
    define_class(
        "WKWebViewConfiguration",
        object,
        8,
        m! { "userContentController" => config_controller, "preferences" => config_preferences,
             "setApplicationNameForUserAgent:" => config_set_app_name, "_setApplicationNameForUserAgent:" => config_set_app_name,
             "applicationNameForUserAgent" => config_app_name, "setWebsiteDataStore:" => ignore1,
             "setMediaTypesRequiringUserActionForPlayback:" => ignore1, "setSuppressesIncrementalRendering:" => ignore1 },
        &[],
    );
    define_class("WKPreferences", object, 8, m! { "setValue:forKey:" => ignore2, "setJavaScriptEnabled:" => ignore1,
        "setJavaScriptCanOpenWindowsAutomatically:" => ignore1 }, &[]);
    define_class(
        "WKUserContentController",
        object,
        8,
        m! { "addScriptMessageHandler:name:" => controller_add_handler, "removeScriptMessageHandlerForName:" => controller_remove_handler,
             "addUserScript:" => ignore1, "removeAllUserScripts" => ignore1 },
        &[],
    );
    define_class("WKScriptMessage", object, 8, m! { "name" => rec_name, "body" => rec_body, "webView" => rec_view,
        "frameInfo" => rec_source_frame }, &[]);
    define_class("WKNavigationAction", object, 8, m! { "request" => rec_request, "targetFrame" => rec_target_frame,
        "sourceFrame" => rec_source_frame, "navigationType" => rec_navigation_type }, &[]);
    define_class("WKFrameInfo", object, 8, m! { "isMainFrame" => rec_main_frame, "request" => rec_request }, &[]);
    define_class("WKNavigation", object, 8, &[], &[]);
    define_class(
        "WKWebView",
        class_named("NSView"),
        8,
        m! {
            "initWithFrame:configuration:" => web_init, "dealloc" => web_dealloc, "configuration" => web_configuration,
            "navigationDelegate" => web_navigation_delegate, "setNavigationDelegate:" => web_set_navigation_delegate,
            "UIDelegate" => web_ui_delegate, "setUIDelegate:" => web_set_ui_delegate, "loadRequest:" => web_load_request,
            "goBack" => web_go_back, "goForward" => web_go_forward, "reload" => web_reload, "stopLoading" => web_stop,
            "canGoBack" => web_can_go_back, "canGoForward" => web_can_go_forward, "isLoading" => web_is_loading,
            "title" => web_title, "URL" => web_url, "setValue:forKey:" => ignore2, "setCustomUserAgent:" => ignore1,
            "setAllowsBackForwardNavigationGestures:" => ignore1, "_setApplicationNameForUserAgent:" => web_set_app_name, "setAllowsMagnification:" => ignore1,
        },
        &[],
    );
    define_class(
        "NSAnimationContext",
        object,
        8,
        m! { "setDuration:" => set_duration, "setTimingFunction:" => ignore1, "setAllowsImplicitAnimation:" => ignore1 },
        m! { "runAnimationGroup:completionHandler:" => animation_run_group, "currentContext" => animation_current },
    );
    define_class("CAMediaTimingFunction", object, 8, &[], m! { "functionWithName:" => timing_function });
    add_methods(class_named("NSView").unwrap(), [
        (sel("animator"), view_animator as *const () as usize),
        (sel("alphaValue"), view_alpha as *const () as usize),
        (sel("setAlphaValue:"), set_duration as *const () as usize),
    ]);
}

/// STARLIGHT_DEBUG_WEBVIEW_OPEN=<url>: opens a forced-visible web window inside the running
/// app (debug aid: checks that web views and the game's GL rendering coexist).
pub fn debug_open(url: &str) {
    let config = new_of("WKWebViewConfiguration");
    let view = msg0(class_named("WKWebView").unwrap() as Id, sel("alloc"));
    web_init(view, sel("initWithFrame:configuration:"), Rect::new(0.0, 0.0, 800.0, 600.0), config);
    release(config);
    if let Some(w) = web(view) {
        w.forced = true;
    }
    let nsurl = msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(url));
    web_load_request(view, sel("loadRequest:"), msg1(class_named("NSURLRequest").unwrap() as Id, sel("requestWithURL:"), nsurl));
}

/// `starlight-rt --webview URL`: a WKWebView outside Roblox, with a script message handler
/// named "test" that prints what the page posts. Exits after the first message or 60 s.
pub fn selftest(url: &str) -> Result<(), String> {
    static GOT: AtomicBool = AtomicBool::new(false);
    extern "C" fn received(_this: Id, _: Sel, _ctl: Id, message: Id) {
        let body = msg0(message, sel("body"));
        println!("message {}: {}", string(msg0(message, sel("name"))), crate::objc::web::to_json(body).map_or("?".into(), |v| v.to_string()));
        GOT.store(true, Relaxed);
    }
    extern "C" fn finished(_this: Id, _: Sel, view: Id, _nav: Id) {
        println!("finished: {}", string(msg0(view, sel("title"))));
    }
    crate::shims::pthread::init_main_thread();
    crate::objc::foundation::init();
    let handler_class = define_class("StarlightWebTest", class_named("NSObject"), 8,
        m! { "userContentController:didReceiveScriptMessage:" => received, "webView:didFinishNavigation:" => finished }, &[]);
    let handler = create_instance(handler_class);
    let config = new_of("WKWebViewConfiguration");
    msg_n(msg0(config, sel("userContentController")), sel("addScriptMessageHandler:name:"), &[handler, s("test")]);
    let view = msg0(class_named("WKWebView").unwrap() as Id, sel("alloc"));
    web_init(view, sel("initWithFrame:configuration:"), Rect::new(0.0, 0.0, 800.0, 600.0), config);
    let w = web(view).ok_or("no web view")?;
    if w.view.is_null() {
        return Err("WebKitGTK unavailable".into());
    }
    w.forced = true;
    w.navigation_delegate = handler;
    let nsurl = msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(url));
    web_load_request(view, sel("loadRequest:"), msg1(class_named("NSURLRequest").unwrap() as Id, sel("requestWithURL:"), nsurl));
    let start = std::time::Instant::now();
    while !GOT.load(Relaxed) && start.elapsed().as_secs() < 60 {
        pump();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if GOT.load(Relaxed) { Ok(()) } else { Err("no script message within 60 s".into()) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn user_agent_products() {
        assert_eq!(
            super::valid_product_list("Roblox/DarwinRobloxApp/0.588.0.5880517 (GlobalDist; RobloxDirectDownload)"),
            "Roblox DarwinRobloxApp/0.588.0.5880517 (GlobalDist; RobloxDirectDownload)"
        );
        assert_eq!(super::valid_product_list("App/1.0 (a/b/c)\n"), "App/1.0 (a/b/c)");
    }
}

//! WKWebView on WebKitGTK (webkit2gtk-4.1, loaded with dlopen so it stays optional).
//!
//! Each WKWebView owns a WebKitWebView in a GTK window, shown while the WKWebView sits in an
//! NSWindow and is not hidden. With the Metal renderer that window is offscreen and `webpanel`
//! draws it inside the game window; with GL it is a window of its own. GTK's main context is
//! pumped from our run loop (`pump`). Navigation and UI delegates get the WebKit callbacks Roblox
//! implements; page scripts reach native code through
//! `window.webkit.messageHandlers.<name>.postMessage(...)`, as on macOS. Cookies go through
//! WKHTTPCookieStore: Roblox copies its login cookie into each web view with it.

use super::*;
use crate::objc::foundation::{block_copy, block_data, block_invoke, rust_block};
use crate::objc::web::{from_json, request};
use std::ffi::{CStr, c_char, c_int, c_void};

pub(super) type G = *mut c_void;

macro_rules! api {
    ($($name:ident: fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        pub(super) struct Api { $(pub(super) $name: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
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
    gtk_window_resize: fn(G, c_int, c_int);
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
    webkit_user_content_manager_add_script: fn(G, G);
    webkit_user_content_manager_remove_all_scripts: fn(G);
    webkit_user_script_new: fn(*const c_char, c_int, c_int, *const *const c_char, *const *const c_char) -> G;
    webkit_user_script_unref: fn(G);
    webkit_web_view_new_with_user_content_manager: fn(G) -> G;
    webkit_web_view_get_settings: fn(G) -> G;
    webkit_settings_set_enable_write_console_messages_to_stdout: fn(G, c_int);
    webkit_settings_set_user_agent: fn(G, *const c_char);
    webkit_web_view_load_request: fn(G, G);
    webkit_uri_request_new: fn(*const c_char) -> G;
    webkit_uri_request_get_uri: fn(G) -> *const c_char;
    webkit_uri_request_get_http_headers: fn(G) -> G;
    soup_message_headers_append: fn(G, *const c_char, *const c_char);
    soup_message_headers_get_one: fn(G, *const c_char) -> *const c_char;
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
    webkit_web_view_evaluate_javascript_finish: fn(G, G, *mut *mut GError) -> G;
    g_error_free: fn(*mut GError);
    webkit_web_context_get_default: fn() -> G;
    webkit_web_context_new_ephemeral: fn() -> G;
    webkit_web_context_set_network_proxy_settings: fn(G, c_int, G);
    webkit_network_proxy_settings_new: fn(*const c_char, *const *const c_char) -> G;
    webkit_network_proxy_settings_free: fn(G);
    webkit_web_context_get_cookie_manager: fn(G) -> G;
    webkit_web_view_new_with_context: fn(G) -> G;
    webkit_web_view_get_user_content_manager: fn(G) -> G;
    webkit_cookie_manager_add_cookie: fn(G, G, G, *const c_void, *mut c_void);
    webkit_cookie_manager_add_cookie_finish: fn(G, G, G) -> c_int;
    webkit_cookie_manager_delete_cookie: fn(G, G, G, *const c_void, *mut c_void);
    webkit_cookie_manager_delete_all_cookies: fn(G);
    webkit_cookie_manager_delete_cookie_finish: fn(G, G, G) -> c_int;
    webkit_cookie_manager_get_all_cookies: fn(G, G, *const c_void, *mut c_void);
    webkit_cookie_manager_get_all_cookies_finish: fn(G, G, G) -> *mut GList;
    soup_cookie_new: fn(*const c_char, *const c_char, *const c_char, *const c_char, c_int) -> G;
    soup_cookie_free: fn(G);
    soup_cookie_set_secure: fn(G, c_int);
    soup_cookie_get_name: fn(G) -> *const c_char;
    soup_cookie_get_value: fn(G) -> *const c_char;
    soup_cookie_get_domain: fn(G) -> *const c_char;
    soup_cookie_get_path: fn(G) -> *const c_char;
    soup_cookie_get_secure: fn(G) -> c_int;
    soup_cookie_get_expires: fn(G) -> G;
    g_date_time_to_unix: fn(G) -> i64;
    g_list_free: fn(*mut GList);
    gtk_offscreen_window_new: fn() -> G;
    gtk_window_set_mnemonic_modifier: fn(G, u32);
    gdk_error_trap_push: fn();
    g_type_name_from_instance: fn(G) -> *const c_char;
    gtk_offscreen_window_get_surface: fn(G) -> G;
    gtk_box_new: fn(c_int, c_int) -> G;
    gtk_box_pack_start: fn(G, G, c_int, c_int, u32);
    gtk_overlay_new: fn() -> G;
    gtk_overlay_add_overlay: fn(G, G);
    gtk_scrolled_window_new: fn(G, G) -> G;
    gtk_scrolled_window_set_policy: fn(G, c_int, c_int);
    gtk_button_new_with_label: fn(*const c_char) -> G;
    gtk_label_new: fn(*const c_char) -> G;
    gtk_label_set_text: fn(G, *const c_char);
    gtk_label_set_ellipsize: fn(G, c_int);
    gtk_widget_set_size_request: fn(G, c_int, c_int);
    gtk_widget_set_sensitive: fn(G, c_int);
    gtk_widget_set_name: fn(G, *const c_char);
    gtk_widget_set_halign: fn(G, c_int);
    gtk_widget_set_valign: fn(G, c_int);
    gtk_widget_set_margin_start: fn(G, c_int);
    gtk_widget_set_margin_top: fn(G, c_int);
    gtk_widget_get_window: fn(G) -> G;
    gtk_widget_get_scale_factor: fn(G) -> c_int;
    gtk_widget_get_allocated_height: fn(G) -> c_int;
    gtk_widget_grab_focus: fn(G);
    gtk_widget_send_focus_change: fn(G, *mut c_void) -> c_int;
    gtk_css_provider_new: fn() -> G;
    gtk_settings_get_default: fn() -> G;
    g_object_set_property: fn(G, *const c_char, *const c_void);
    gtk_css_provider_load_from_data: fn(G, *const c_char, isize, *mut c_void) -> c_int;
    gtk_style_context_add_provider_for_screen: fn(G, G, u32);
    gtk_main_do_event: fn(*mut c_void);
    gtk_clipboard_get_selection: fn(G) -> G;
    gdk_keymap_get_for_display: fn(G) -> G;
    gdk_keymap_get_entries_for_keyval: fn(G, u32, *mut *mut [u32; 3], *mut c_int) -> c_int;
    gtk_selection_data_get_text: fn(G) -> *mut c_char;
    gdk_atom_intern: fn(*const c_char, c_int) -> G;
    gdk_screen_get_default: fn() -> G;
    gdk_display_get_default: fn() -> G;
    gdk_display_get_default_seat: fn(G) -> G;
    gdk_seat_get_pointer: fn(G) -> G;
    gdk_seat_get_keyboard: fn(G) -> G;
    gdk_event_new: fn(c_int) -> *mut c_void;
    gdk_event_free: fn(*mut c_void);
    gdk_event_set_device: fn(*mut c_void, G);
    gdk_window_get_children: fn(G) -> *mut GList;
    gdk_window_get_position: fn(G, *mut c_int, *mut c_int);
    gdk_window_get_width: fn(G) -> c_int;
    gdk_window_get_height: fn(G) -> c_int;
    gdk_window_is_visible: fn(G) -> c_int;
    gdk_window_process_updates: fn(G, c_int);
    gdk_unicode_to_keyval: fn(u32) -> u32;
    cairo_image_surface_create_for_data: fn(*mut u8, c_int, c_int, c_int, c_int) -> G;
    cairo_create: fn(G) -> G;
    cairo_set_source_surface: fn(G, G, f64, f64);
    cairo_scale: fn(G, f64, f64);
    cairo_paint: fn(G);
    cairo_destroy: fn(G);
    cairo_surface_destroy: fn(G);
    webkit_web_view_set_zoom_level: fn(G, f64);
    webkit_hit_test_result_context_is_link: fn(G) -> c_int;
    webkit_hit_test_result_context_is_editable: fn(G) -> c_int;
    webkit_option_menu_get_n_items: fn(G) -> u32;
    webkit_option_menu_get_item: fn(G, u32) -> G;
    webkit_option_menu_activate_item: fn(G, u32);
    webkit_option_menu_close: fn(G);
    webkit_option_menu_item_get_label: fn(G) -> *const c_char;
    webkit_option_menu_item_is_enabled: fn(G) -> c_int;
}

#[repr(C)]
pub(super) struct GList {
    pub(super) data: G,
    pub(super) next: *mut GList,
    prev: *mut GList,
}
/// Copies a GList's data pointers and frees the list itself.
pub(super) fn take_list(api: &Api, list: *mut GList) -> Vec<G> {
    let mut out = Vec::new();
    let mut l = list;
    while !l.is_null() {
        unsafe {
            out.push((*l).data);
            l = (*l).next;
        }
    }
    unsafe { (api.g_list_free)(list) };
    out
}

/// Web pages keep their data (cache, local storage) in the profile's own folder, $STARLIGHT_WEB_DATA; the pages' cache can hold
/// Roblox's login cookie. WebKit asks GLib for the user's folders, and GLib remembers its first answer: so it is asked here, with
/// the environment changed for just that long. Fonts and the shader caches keep the real folders.
unsafe fn own_web_data() {
    let Some(dir) = std::env::var_os("STARLIGHT_WEB_DATA") else { return };
    for (var, sub, get) in [("XDG_DATA_HOME", "data", "g_get_user_data_dir\0"), ("XDG_CACHE_HOME", "cache", "g_get_user_cache_dir\0")] {
        let before = std::env::var_os(var);
        let Some(f) = sym(get) else { return };
        unsafe {
            std::env::set_var(var, std::path::Path::new(&dir).join(sub));
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(f)();
            match before {
                Some(v) => std::env::set_var(var, v),
                None => std::env::remove_var(var),
            }
        }
    }
}

static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();

/// Loads WebKitGTK and initialises GTK on first use (main thread only).
pub(super) fn api() -> Option<&'static Api> {
    API.get_or_init(|| unsafe {
        // NVIDIA's driver often shows a blank page with WebKit's DMA-BUF renderer.
        libc::setenv(c"WEBKIT_DISABLE_DMABUF_RENDERER".as_ptr(), c"1".as_ptr(), 0);
        if libc::dlopen(c"libwebkit2gtk-4.1.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL).is_null() {
            eprintln!("starlight-rt: webview: WebKitGTK (webkit2gtk-4.1) not found; web pages will not show");
            return None;
        }
        let api = load_api()?;
        own_web_data();
        if (api.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) == 0 {
            eprintln!("starlight-rt: webview: gtk_init failed");
            return None;
        }
        // On X11 GDK ends the program at any X error, and our offscreen windows are none to the X server.
        // Never popped: an error of GTK's is not worth the game.
        (api.gdk_error_trap_push)();
        // Without compositing mode, WebKit's UI process (ours) creates no GL contexts of its own. On X11 such pages get no
        // mouse wheel (WebKit 2.54), so there it stays on when the game does not draw with GL.
        let x11 = text((api.g_type_name_from_instance)((api.gdk_display_get_default)())) == "GdkX11Display";
        let off = if x11 && webpanel::available() { c"0" } else { c"1" };
        libc::setenv(c"WEBKIT_DISABLE_COMPOSITING_MODE".as_ptr(), off.as_ptr(), 0);
        Some(api)
    })
    .as_ref()
}
pub(super) fn connect(api: &Api, obj: G, signal: &CStr, handler: *const (), data: usize) {
    unsafe { (api.g_signal_connect_data)(obj, signal.as_ptr(), handler.cast(), data as *mut c_void, std::ptr::null(), 0) };
}
pub(super) fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}
pub(super) fn c(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s.replace('\0', "")).unwrap()
}

// ---- configuration objects -----------------------------------------------------------------

struct Config {
    controller: Id,
    preferences: Id,
    app_name: String,
    /// The WKWebsiteDataStore (retained), once asked for or set.
    store: Id,
}
impl Drop for Config {
    fn drop(&mut self) {
        release(self.controller);
        release(self.preferences);
        release(self.store);
    }
}
fn config(this: Id) -> &'static mut Config {
    if state::<Config>(this).is_none() {
        set_state(this, Config { controller: new_of("WKUserContentController"), preferences: new_of("WKPreferences"), app_name: String::new(), store: 0 });
    }
    state::<Config>(this).unwrap()
}
extern "C" fn config_controller(this: Id, _: Sel) -> Id {
    config(this).controller
}
extern "C" fn config_set_controller(this: Id, _: Sel, controller: Id) {
    release(std::mem::replace(&mut config(this).controller, retain(controller)));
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

// ---- data stores and their cookies ----------------------------------------------------------

/// A WKWebsiteDataStore and its WKHTTPCookieStore share this state: the WebKitGTK context that holds the
/// data. The default store is WebKitGTK's default context; each non-persistent one has a context of its own.
struct Store {
    context: G,
    persistent: bool,
}
/// `STARLIGHT_PROXY`: the pages of this context load through it.
unsafe fn proxied(api: &Api, context: G) -> G {
    if let Ok(proxy) = std::env::var("STARLIGHT_PROXY") {
        const CUSTOM: c_int = 2;
        unsafe {
            let settings = (api.webkit_network_proxy_settings_new)(c(&proxy).as_ptr(), std::ptr::null());
            (api.webkit_web_context_set_network_proxy_settings)(context, CUSTOM, settings);
            (api.webkit_network_proxy_settings_free)(settings);
        }
    }
    context
}
extern "C" fn store_default(_cls: Id, _: Sel) -> Id {
    static DEFAULT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *DEFAULT.get_or_init(|| {
        let o = new_of("WKWebsiteDataStore");
        unsafe { (*header(o)).refs.store(isize::MAX / 2, Relaxed) };
        set_state(o, Store { context: api().map_or(std::ptr::null_mut(), |a| unsafe { proxied(a, (a.webkit_web_context_get_default)()) }), persistent: true });
        o
    })
}
/// ponytail: the context is never freed (Roblox makes one per rewarded-video page); free it with the store if that grows.
extern "C" fn store_non_persistent(_cls: Id, _: Sel) -> Id {
    let o = new_of("WKWebsiteDataStore");
    set_state(o, Store { context: api().map_or(std::ptr::null_mut(), |a| unsafe { proxied(a, (a.webkit_web_context_new_ephemeral)()) }), persistent: false });
    autorelease(o)
}
extern "C" fn store_is_persistent(this: Id, _: Sel) -> bool {
    state::<Store>(this).is_none_or(|s| s.persistent)
}
extern "C" fn store_cookies(this: Id, _: Sel) -> Id {
    let o = new_of("WKHTTPCookieStore");
    if let Some(s) = state::<Store>(this) {
        set_state(o, Store { context: s.context, persistent: s.persistent });
    }
    autorelease(o)
}
extern "C" fn config_store(this: Id, _: Sel) -> Id {
    if config(this).store == 0 {
        config(this).store = retain(store_default(0, sel("defaultDataStore")));
    }
    config(this).store
}
extern "C" fn config_set_store(this: Id, _: Sel, store: Id) {
    release(std::mem::replace(&mut config(this).store, retain(store)));
}

fn cookie_manager(store: Id) -> Option<(&'static Api, G)> {
    let context = state::<Store>(store)?.context;
    (!context.is_null()).then(|| (api().unwrap(), unsafe { (api().unwrap().webkit_web_context_get_cookie_manager)(context) }))
}
/// A SoupCookie for an NSHTTPCookie (the caller frees it).
fn soup_cookie(api: &Api, cookie: Id) -> G {
    let p = crate::objc::web::cookie_parts(cookie);
    let [name, value, domain, path] = [&p.name, &p.value, &p.domain, &p.path].map(|f| c(f));
    let age = p.expires.map_or(-1, |t| (t - crate::objc::web::now()).clamp(0.0, i32::MAX as f64) as c_int);
    unsafe {
        let sc = (api.soup_cookie_new)(name.as_ptr(), value.as_ptr(), domain.as_ptr(), path.as_ptr(), age);
        (api.soup_cookie_set_secure)(sc, p.secure as c_int);
        sc
    }
}
/// Calls (and releases) a copied completion block that takes no arguments.
fn complete(block: usize) {
    if block != 0 {
        let pool = pool_push();
        let f: extern "C" fn(Id) = unsafe { std::mem::transmute(block_invoke(block)) };
        f(block);
        pool_pop(pool);
        release(block);
    }
}
extern "C" fn cookie_added(manager: G, result: G, block: usize) {
    unsafe { (api().unwrap().webkit_cookie_manager_add_cookie_finish)(manager, result, std::ptr::null_mut()) };
    complete(block);
}
extern "C" fn cookie_deleted(manager: G, result: G, block: usize) {
    unsafe { (api().unwrap().webkit_cookie_manager_delete_cookie_finish)(manager, result, std::ptr::null_mut()) };
    complete(block);
}
extern "C" fn cookies_set(this: Id, _: Sel, cookie: Id, completion: Id) {
    let block = block_copy(completion);
    let Some((api, manager)) = cookie_manager(this).filter(|_| cookie != 0) else { return complete(block) };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        let c = crate::objc::web::cookie_parts(cookie);
        eprintln!("starlight-rt: webview: page gets cookie {} for {}", c.name, c.domain);
    }
    unsafe {
        let sc = soup_cookie(api, cookie);
        (api.webkit_cookie_manager_add_cookie)(manager, sc, std::ptr::null_mut(), cookie_added as *const c_void, block as *mut c_void);
        (api.soup_cookie_free)(sc);
    }
}
/// What the store holds, for programs that clear it (Roblox Studio before each login): one record that stands for everything.
extern "C" fn store_records(_this: Id, _: Sel, _types: Id, completion: Id) {
    let block = block_copy(completion);
    super::runloop::run_on_main(move || give_cookies(block, vec![new_of("WKWebsiteDataRecord")]));
}
extern "C" fn rec_no_types(_this: Id, _: Sel) -> Id {
    msg0(class_named("NSSet").unwrap() as Id, sel("set"))
}
extern "C" fn record_name(_this: Id, _: Sel) -> Id {
    s("roblox.com")
}
// ponytail: cookies only; WebKit's caches and page storage go too once something depends on it
extern "C" fn store_remove(this: Id, _: Sel, _types: Id, _which: Id, completion: Id) {
    let block = block_copy(completion);
    if let Some((api, manager)) = cookie_manager(this) {
        unsafe { (api.webkit_cookie_manager_delete_all_cookies)(manager) };
    }
    super::runloop::run_on_main(move || complete(block));
}
extern "C" fn cookies_set_only(this: Id, sel: Sel, cookie: Id) {
    cookies_set(this, sel, cookie, 0);
}
extern "C" fn cookies_delete(this: Id, _: Sel, cookie: Id, completion: Id) {
    let block = block_copy(completion);
    let Some((api, manager)) = cookie_manager(this).filter(|_| cookie != 0) else { return complete(block) };
    unsafe {
        let sc = soup_cookie(api, cookie);
        (api.webkit_cookie_manager_delete_cookie)(manager, sc, std::ptr::null_mut(), cookie_deleted as *const c_void, block as *mut c_void);
        (api.soup_cookie_free)(sc);
    }
}
extern "C" fn cookies_get_all(this: Id, _: Sel, completion: Id) {
    let block = block_copy(completion);
    match cookie_manager(this) {
        Some((api, manager)) => unsafe {
            (api.webkit_cookie_manager_get_all_cookies)(manager, std::ptr::null_mut(), cookies_got as *const c_void, block as *mut c_void)
        },
        None => give_cookies(block, Vec::new()),
    }
}
extern "C" fn cookies_got(manager: G, result: G, block: usize) {
    let api = api().unwrap();
    let list = unsafe { (api.webkit_cookie_manager_get_all_cookies_finish)(manager, result, std::ptr::null_mut()) };
    let cookies: Vec<Id> = take_list(api, list)
        .into_iter()
        .map(|sc| unsafe {
            let expires = (api.soup_cookie_get_expires)(sc);
            let cookie = crate::objc::web::make_cookie(&crate::objc::web::Parsed {
                name: text((api.soup_cookie_get_name)(sc)),
                value: text((api.soup_cookie_get_value)(sc)),
                domain: text((api.soup_cookie_get_domain)(sc)),
                path: text((api.soup_cookie_get_path)(sc)),
                expires: (!expires.is_null()).then(|| (api.g_date_time_to_unix)(expires) as f64),
                secure: (api.soup_cookie_get_secure)(sc) != 0,
            });
            (api.soup_cookie_free)(sc);
            cookie
        })
        .collect();
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        let names: Vec<_> = cookies.iter().map(|&c| crate::objc::web::cookie_parts(c).name).collect();
        eprintln!("starlight-rt: webview: page has cookies {names:?}");
    }
    give_cookies(block, cookies);
}
/// Hands owned NSHTTPCookies to a copied `void (^)(NSArray *)` block and releases both.
fn give_cookies(block: usize, cookies: Vec<Id>) {
    let list = array(cookies.clone());
    cookies.into_iter().for_each(|o| release(o));
    if block != 0 {
        let pool = pool_push();
        let f: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(block_invoke(block)) };
        f(block, list);
        pool_pop(pool);
        release(block);
    }
    release(list);
}

/// Script message handlers by name (retained, as WebKit does), the app's own scripts, and the GTK manager once a
/// web view uses this controller.
struct Controller {
    handlers: Vec<(String, Id)>,
    scripts: Vec<Id>,
    manager: G,
    view: Id,
}
fn controller(this: Id) -> &'static mut Controller {
    if state::<Controller>(this).is_none() {
        set_state(this, Controller { handlers: Vec::new(), scripts: Vec::new(), manager: std::ptr::null_mut(), view: 0 });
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
/// WKUserScript: a script of the app's that runs in each page, before or after the page's own.
struct UserScript {
    source: String,
    at_end: i64,
    main_frame: bool,
}
extern "C" fn script_init(this: Id, _: Sel, source: Id, at_end: i64, main_frame: bool) -> Id {
    set_state(this, UserScript { source: string(source), at_end, main_frame });
    this
}
fn add_script(api: &Api, manager: G, script: Id) {
    let Some(script) = state::<UserScript>(script).filter(|_| !manager.is_null()) else { return };
    let source = c(&script.source);
    unsafe {
        let made = (api.webkit_user_script_new)(source.as_ptr(), script.main_frame as c_int, script.at_end as c_int, std::ptr::null(), std::ptr::null());
        (api.webkit_user_content_manager_add_script)(manager, made);
        (api.webkit_user_script_unref)(made);
    }
}
extern "C" fn controller_add_script(this: Id, _: Sel, script: Id) {
    let ctl = controller(this);
    ctl.scripts.push(retain(script));
    if let Some(api) = api() {
        add_script(api, ctl.manager, script);
    }
}
extern "C" fn controller_remove_scripts(this: Id, _: Sel) {
    let ctl = controller(this);
    ctl.scripts.drain(..).for_each(|o| release(o));
    if let (Some(api), false) = (api(), ctl.manager.is_null()) {
        unsafe { (api.webkit_user_content_manager_remove_all_scripts)(ctl.manager) };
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
    /// "scheme://host" of the page behind it, where known.
    origin: String,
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
fn frame_info(request: Id, main_frame: bool, origin: String) -> Id {
    record("WKFrameInfo", Record { name: String::new(), body: 0, request: retain(request), view: 0, main_frame, target_frame: true, navigation_type: 0, origin })
}
/// "scheme://host:port" of an address, empty if it has none.
fn origin_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return String::new() };
    format!("{scheme}://{}", rest.split(['/', '?', '#']).next().unwrap_or(""))
}
/// WKSecurityOrigin, or nil where the frame's page is unknown.
extern "C" fn rec_origin(this: Id, _: Sel) -> Id {
    use crate::objc::reflect::set_object;
    let Some((scheme, host)) = rec(this).and_then(|r| r.origin.split_once("://")) else { return 0 };
    let origin = autorelease(new_of("WKSecurityOrigin"));
    set_object(origin, sel("setProtocol:"), s(scheme));
    set_object(origin, sel("setHost:"), s(host.split(':').next().unwrap_or("")));
    origin
}
extern "C" fn origin_port(_this: Id, _: Sel) -> isize {
    0 // "the scheme's own port"
}
extern "C" fn rec_target_frame(this: Id, _: Sel) -> Id {
    match rec(this) {
        Some(r) if r.target_frame => frame_info(r.request, true, String::new()),
        _ => 0,
    }
}
extern "C" fn rec_source_frame(this: Id, _: Sel) -> Id {
    rec(this).map_or(0, |r| frame_info(r.request, r.main_frame, r.origin.clone()))
}

// ---- WKWebView ------------------------------------------------------------------------------

pub(super) struct Web {
    pub(super) view: G,
    pub(super) window: G,
    /// Set when `window` is offscreen and drawn inside the game window.
    pub(super) panel: Option<webpanel::Panel>,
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

pub(super) fn web(this: Id) -> Option<&'static mut Web> {
    let p = WEBS.lock().unwrap().iter().find(|w| w.0 == this).map(|w| w.1)?;
    Some(unsafe { &mut *(p as *mut Web) })
}

extern "C" fn web_init(this: Id, _: Sel, frame: Rect, configuration: Id) -> Id {
    view_init_frame(this, sel("initWithFrame:"), frame);
    let configuration = if configuration == 0 { new_of("WKWebViewConfiguration") } else { retain(configuration) };
    let mut w = Web { view: std::ptr::null_mut(), window: std::ptr::null_mut(), panel: None, config: configuration, navigation_delegate: 0, ui_delegate: 0, shown: false, forced: false, dismissed: false };
    if let Some(api) = api() {
        let ctl_obj = config(configuration).controller;
        let ctl = controller(ctl_obj);
        ctl.view = this;
        let fresh = ctl.manager.is_null();
        // WebKitGTK takes a context or a user content manager, not both: a view of a non-persistent store brings its own manager.
        let store = state::<Store>(config(configuration).store).filter(|s| fresh && !s.persistent && !s.context.is_null());
        unsafe {
            if let Some(store) = store {
                w.view = (api.webkit_web_view_new_with_context)(store.context);
                ctl.manager = (api.webkit_web_view_get_user_content_manager)(w.view);
            } else {
                if fresh {
                    ctl.manager = (api.webkit_user_content_manager_new)();
                }
                w.view = (api.webkit_web_view_new_with_user_content_manager)(ctl.manager);
            }
            set_user_agent(api, w.view, &config(configuration).app_name);
            if webpanel::available() {
                let (window, panel) = webpanel::build(api, w.view, this);
                (w.window, w.panel) = (window, Some(panel));
            } else {
                w.window = (api.gtk_window_new)(0);
                let size = if frame.size.w >= 320.0 && frame.size.h >= 240.0 { frame.size } else { Size { w: 1000.0, h: 700.0 } };
                (api.gtk_window_set_default_size)(w.window, size.w as c_int, size.h as c_int);
                (api.gtk_window_set_title)(w.window, c"Roblox".as_ptr());
                (api.gtk_container_add)(w.window, w.view);
                connect(api, w.window, c"delete-event", on_delete as *const (), this);
            }
        }
        if fresh {
            for (name, _) in controller(ctl_obj).handlers.clone() {
                register(api, ctl_obj, &name);
            }
            controller(ctl_obj).scripts.iter().for_each(|&s| add_script(api, controller(ctl_obj).manager, s));
        }
        connect(api, w.view, c"load-changed", on_load_changed as *const (), this);
        connect(api, w.view, c"load-failed", on_load_failed as *const (), this);
        connect(api, w.view, c"decide-policy", on_decide_policy as *const (), this);
        connect(api, w.view, c"create", on_create as *const (), this);
        connect(api, w.view, c"close", on_close as *const (), this);
        connect(api, w.view, c"notify::title", on_title as *const (), this);
    }
    WEBS.lock().unwrap().push((this, Box::into_raw(Box::new(w)) as usize));
    super::gl::restore_current();
    this
}
/// WebKitGTK accepts only RFC 9110 product tokens ("name/version", comments in parentheses)
/// where Apple's WebKit takes any app name. Roblox's "Roblox/DarwinRobloxApp/0.588..." has two
/// slashes: it becomes "Roblox/Darwin RobloxApp/0.588...", because Roblox's site offers its app
/// bridge (joining a server from a page) only to user agents with "Roblox/Darwin" in them. Any other
/// such word is split at its first slash, and anything outside visible ASCII turns into spaces.
fn valid_product_list(name: &str) -> String {
    let name = name.replace("Roblox/DarwinRobloxApp/", "Roblox/Darwin RobloxApp/");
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
        unsafe { (api.webkit_settings_set_enable_write_console_messages_to_stdout)((api.webkit_web_view_get_settings)(view), 1) };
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

/// Whether a web view with a window of its own is on screen.
pub fn any_shown() -> bool {
    WEBS.lock().unwrap().iter().any(|&(_, p)| unsafe { (*(p as *const Web)).shown && (*(p as *const Web)).panel.is_none() })
}

/// Runs pending GTK work and shows or hides web windows. Returns whether any web view lives
/// (the run loop then keeps its waits short).
pub fn pump() -> Option<f64> {
    let Some(Some(api)) = API.get() else { return None };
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
                    if w.panel.is_none() {
                        (api.gtk_window_present)(w.window);
                    }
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
                        close.push((this, w.panel.is_some(), w.window as usize));
                    }
                    Some(_) => {}
                }
            }
        }
        for (this, embedded, window) in close {
            eprintln!("starlight-rt: webview: debug close");
            // May free the view: nothing above is used after.
            if embedded { self::close(this) } else { unsafe { (api.gtk_window_close)(window as G) } }
        }
    }
    let mut worked = false;
    let start = std::time::Instant::now();
    for _ in 0..64 {
        if unsafe { (api.g_main_context_iteration)(std::ptr::null_mut(), 0) } == 0 {
            break;
        }
        worked = true;
    }
    let top = WEBS.lock().unwrap().iter().rev().find(|w| unsafe { (*(w.1 as *const Web)).shown && (*(w.1 as *const Web)).panel.is_some() }).map(|w| w.0);
    if worked && let Some(w) = top.and_then(web) {
        // Paint now what WebKit just delivered: GTK would wait for its own 60 Hz clock, out of step with WebKit's.
        unsafe { (api.gdk_window_process_updates)((api.gtk_widget_get_window)(w.window), 1) };
    }
    crate::overlay::lag::gtk(start);
    webpanel::update(api, top);
    if worked || toggled {
        super::gl::restore_current(); // GTK may have left its GL context current on this thread
    }
    if webs.is_empty() {
        return None;
    }
    // A page frame takes several rounds between WebKit's processes and GTK's clock: look often while there is work.
    static BUSY: Mutex<f64> = Mutex::new(0.0);
    let now = super::runloop::now();
    let mut busy = BUSY.lock().unwrap();
    if worked {
        *busy = now;
    }
    Some(if top.is_some() && now - *busy < 0.25 { 0.001 } else { 0.008 })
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
/// A page's value as an object; what has no counterpart (undefined, a function) is nil.
unsafe fn from_js(api: &Api, value: G) -> Id {
    unsafe {
        if (api.jsc_value_is_string)(value) != 0 {
            let p = (api.jsc_value_to_string)(value);
            let s = crate::objc::foundation::nsstring(&text(p));
            (api.g_free)(p.cast());
            return s;
        }
        let p = (api.jsc_value_to_json)(value, 0);
        if p.is_null() {
            return 0;
        }
        let json = text(p);
        (api.g_free)(p.cast());
        serde_json::from_str(&json).map_or(0, |v| from_json(&v, false))
    }
}
extern "C" fn web_evaluate(this: Id, _: Sel, script: Id, done: Id) {
    let Some((api, view)) = gview(this) else { return };
    let script = c(&string(script));
    let n = std::ptr::null_mut();
    let done = if done == 0 { 0 } else { msg0(done, sel("copy")) };
    unsafe { (api.webkit_web_view_evaluate_javascript)(view, script.as_ptr(), -1, std::ptr::null(), std::ptr::null(), n, on_evaluated as *const () as G, done as G) };
}
extern "C" fn on_evaluated(view: G, result: G, done: usize) {
    let api = api().unwrap();
    let mut error: *mut GError = std::ptr::null_mut();
    let value = unsafe { (api.webkit_web_view_evaluate_javascript_finish)(view, result, &mut error) };
    let pool = pool_push();
    let (mut answer, mut problem) = (0, 0);
    if !value.is_null() {
        answer = unsafe { from_js(api, value) };
        unsafe { (api.g_object_unref)(value) };
    } else if !error.is_null() {
        const EXCEPTION: isize = 4; // WKErrorJavaScriptExceptionOccurred
        let what = text(unsafe { (*error).message });
        if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
            eprintln!("starlight-rt: webview: script failed: {what}");
        }
        problem = web_error("WKErrorDomain", EXCEPTION, &what);
        unsafe { (api.g_error_free)(error) };
    }
    if done != 0 {
        let f: extern "C" fn(Id, Id, Id) = unsafe { std::mem::transmute(block_invoke(done)) };
        f(done, answer, problem);
        release(done);
    }
    release(answer);
    pool_pop(pool);
}
fn web_error(domain: &str, code: isize, message: &str) -> Id {
    let info = crate::objc::collections::dictionary_from(&[(s("NSLocalizedDescription"), s(message))], "NSDictionary");
    let error = msg_n(class_named("NSError").unwrap() as Id, sel("errorWithDomain:code:userInfo:"), &[s(domain), code as usize, info]);
    release(info);
    error
}
#[repr(C)]
pub(super) struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}
extern "C" fn on_load_failed(_view: G, event: u32, uri: *const c_char, error: *const GError, this: usize) -> c_int {
    let Some(w) = web(this) else { return 0 };
    let (code, message) = if error.is_null() { (0, String::new()) } else { unsafe { ((*error).code, text((*error).message)) } };
    eprintln!("starlight-rt: webview: failed to load {}: {message}", text(uri));
    let pool = pool_push();
    let err = web_error("WebKitErrorDomain", code as isize, &message);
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
extern "C" fn on_decide_policy(gview: G, decision: G, kind: c_int, this: usize) -> c_int {
    const SELECTOR: &str = "webView:decidePolicyForNavigationAction:decisionHandler:";
    let (Some(w), Some(Some(api))) = (web(this), API.get()) else { return 0 };
    let delegate = w.navigation_delegate;
    if kind == 2 || delegate == 0 || !responds(isa(delegate), sel(SELECTOR)) {
        return 0;
    }
    let pool = pool_push();
    let (uri, navigation_type, origin, page) = unsafe {
        let action = (api.webkit_navigation_policy_decision_get_navigation_action)(decision);
        let request = (api.webkit_navigation_action_get_request)(action);
        let uri = text((api.webkit_uri_request_get_uri)(request));
        // WebKitGTK does not say which frame asks. The request's Referer does, and no page can put another page's name there.
        let headers = (api.webkit_uri_request_get_http_headers)(request);
        let referer = if headers.is_null() { std::ptr::null() } else { (api.soup_message_headers_get_one)(headers, c"Referer".as_ptr()) };
        let origin = if referer.is_null() { String::new() } else { origin_of(&text(referer)) };
        let page = (api.webkit_web_view_get_uri)(gview);
        let page = if page.is_null() { String::new() } else { origin_of(&text(page)) };
        // WebKitGTK: link, form, back/forward, reload, resubmit, other; WebKit's other is -1.
        let t = (api.webkit_navigation_action_get_navigation_type)(action);
        (uri, if (0..=4).contains(&t) { t as isize } else { -1 }, origin, page)
    };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: decide {} {uri} (type {navigation_type}, from {origin:?} on {page:?})", if kind == 0 { "navigation" } else { "new window" });
    }
    let url = msg1(class_named("NSURL").unwrap() as Id, sel("URLWithString:"), s(&uri));
    let req = msg1(class_named("NSURLRequest").unwrap() as Id, sel("requestWithURL:"), url);
    // main_frame is the asking frame's: Studio takes messages from a page only when its main frame sends them.
    let main_frame = !origin.is_empty() && origin == page;
    let action = record("WKNavigationAction", Record { name: String::new(), body: 0, request: retain(req), view: this, main_frame, target_frame: kind == 0, navigation_type, origin });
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
    if w.panel.is_some() {
        return webpanel::set_title(api, w);
    }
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
    }
    close(this);
    1
}
/// The user closed the web view: take it off screen and press the page's own close button.
pub(super) fn close(this: Id) {
    if let Some(w) = web(this) {
        w.forced = false;
        w.dismissed = true;
        // Press the in-app browser's own close button (Roblox's controller is the delegate).
        if !delegate_call(w.navigation_delegate, "closeButtonAction:", &[0])
            && !delegate_call(w.navigation_delegate, "closeWebViewClicked", &[])
        {
            delegate_call(w.ui_delegate, "webViewDidClose:", &[this]);
        }
    }
}
extern "C" fn on_script_message(_manager: G, result: G, data: *const HandlerRef) {
    let Some(Some(api)) = API.get() else { return };
    let h = unsafe { &*data };
    let ctl = controller(h.controller);
    let Some(&(_, handler)) = ctl.handlers.iter().find(|(n, _)| *n == h.name) else { return };
    let body = unsafe { from_js(api, (api.webkit_javascript_result_get_js_value)(result)) };
    if std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some() {
        eprintln!("starlight-rt: webview: message to {}: {:?}", h.name, crate::objc::web::to_json(body));
    }
    let pool = pool_push();
    let message = record("WKScriptMessage", Record { name: h.name.clone(), body, request: 0, view: ctl.view, main_frame: true, target_frame: true, navigation_type: 0, origin: String::new() });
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
             "applicationNameForUserAgent" => config_app_name, "setWebsiteDataStore:" => config_set_store,
             "websiteDataStore" => config_store, "setMediaTypesRequiringUserActionForPlayback:" => ignore1, "setSuppressesIncrementalRendering:" => ignore1, "setProcessPool:" => ignore1,
             "setUserContentController:" => config_set_controller },
        &[],
    );
    define_class("WKWebsiteDataRecord", object, 8, m! { "displayName" => record_name, "dataTypes" => rec_no_types }, &[]);
    define_class("WKWebsiteDataStore", object, 8, m! { "fetchDataRecordsOfTypes:completionHandler:" => store_records,
        "removeDataOfTypes:forDataRecords:completionHandler:" => store_remove, "removeDataOfTypes:modifiedSince:completionHandler:" => store_remove, "httpCookieStore" => store_cookies, "isPersistent" => store_is_persistent },
        m! { "defaultDataStore" => store_default, "nonPersistentDataStore" => store_non_persistent });
    define_class("WKHTTPCookieStore", object, 8, m! { "setCookie:completionHandler:" => cookies_set, "setCookie:" => cookies_set_only,
        "deleteCookie:completionHandler:" => cookies_delete, "getAllCookies:" => cookies_get_all }, &[]);
    define_class("WKPreferences", object, 8, m! { "setValue:forKey:" => ignore2, "setJavaScriptEnabled:" => ignore1,
        "setJavaScriptCanOpenWindowsAutomatically:" => ignore1 }, &[]);
    define_class(
        "WKUserContentController",
        object,
        8,
        m! { "addScriptMessageHandler:name:" => controller_add_handler, "removeScriptMessageHandlerForName:" => controller_remove_handler,
             "addUserScript:" => controller_add_script, "removeAllUserScripts" => controller_remove_scripts },
        &[],
    );
    define_class("WKUserScript", object, 8, m! { "initWithSource:injectionTime:forMainFrameOnly:" => script_init }, &[]);
    define_class("WKScriptMessage", object, 8, m! { "name" => rec_name, "body" => rec_body, "webView" => rec_view,
        "frameInfo" => rec_source_frame }, &[]);
    define_class("WKNavigationAction", object, 8, m! { "request" => rec_request, "targetFrame" => rec_target_frame,
        "sourceFrame" => rec_source_frame, "navigationType" => rec_navigation_type }, &[]);
    define_class("WKFrameInfo", object, 8, m! { "isMainFrame" => rec_main_frame, "request" => rec_request, "securityOrigin" => rec_origin }, &[]);
    {
        use crate::objc::reflect::{get, set_object};
        define_class("WKSecurityOrigin", object, 8, m! { "protocol" => get, "host" => get, "port" => origin_port, "setProtocol:" => set_object, "setHost:" => set_object }, &[]);
    }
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
            "title" => web_title, "URL" => web_url, "evaluateJavaScript:completionHandler:" => web_evaluate, "setValue:forKey:" => ignore2, "setCustomUserAgent:" => ignore1,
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
    // Roblox's own web view controller, put on screen the way its app delegate does it.
    if let Some(class) = class_named("EmbeddedWebView")
        && let Some(content) = window_state(app().key_window).map(|w| w.content)
    {
        let init: extern "C" fn(Id, Sel, Rect, bool, Id, Id, bool) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        let inset: extern "C" fn(Id, Sel, Rect) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        let view = init(msg0(class as Id, sel("alloc")), sel("initWithFrame:inFullscreen:withTitle:withDelegate:isVisible:"), view_state(content).unwrap().frame, true, s("Debug"), 0, true);
        inset(view, sel("updateEdgeInsets:"), Rect::new(0.0, 64.0, 0.0, 0.0)); // top, left, bottom, right
        msg1(content, sel("addSubview:"), msg0(view, sel("getView")));
        msg1(view, sel("loadUrl:"), s(url));
        return;
    }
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
    /// Studio's way to get messages out of a page: an address that is never loaded.
    extern "C" fn decide(_this: Id, _: Sel, _view: Id, action: Id, decided: Id) {
        let url = msg0(msg0(action, sel("request")), sel("URL"));
        let bus = string(msg0(url, sel("host"))) == "studiomsgbus.rbx.com";
        if bus {
            let source = msg0(action, sel("sourceFrame"));
            let components = msg_n(class_named("NSURLComponents").unwrap() as Id, sel("componentsWithURL:resolvingAgainstBaseURL:"), &[url, 0]);
            let item = crate::objc::collections::items(msg0(components, sel("queryItems")))[0];
            println!("bus: {:?} = {:?} from {:?}, main frame: {}", string(msg0(item, sel("name"))), string(msg0(item, sel("value"))),
                string(msg0(msg0(source, sel("securityOrigin")), sel("host"))), msg0(source, sel("isMainFrame")) & 1 == 1);
        }
        let f: extern "C" fn(Id, isize) = unsafe { std::mem::transmute(block_invoke(decided)) };
        f(decided, !bus as isize);
    }
    crate::shims::pthread::init_main_thread();
    crate::objc::foundation::init();
    let handler_class = define_class("StarlightWebTest", class_named("NSObject"), 8,
        m! { "webView:decidePolicyForNavigationAction:decisionHandler:" => decide, "userContentController:didReceiveScriptMessage:" => received, "webView:didFinishNavigation:" => finished }, &[]);
    let handler = create_instance(handler_class);
    let config = new_of("WKWebViewConfiguration");
    msg_n(msg0(config, sel("userContentController")), sel("addScriptMessageHandler:name:"), &[handler, s("test")]);
    let script = script_init(new_of("WKUserScript"), sel("init"), s("window.fromApp = 'yes'"), 0, true);
    controller_add_script(msg0(config, sel("userContentController")), sel("addUserScript:"), script);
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
            "Roblox/Darwin RobloxApp/0.588.0.5880517 (GlobalDist; RobloxDirectDownload)"
        );
        assert_eq!(super::valid_product_list("App/1.0 (a/b/c)\n"), "App/1.0 (a/b/c)");
    }
}

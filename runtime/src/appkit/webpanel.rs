//! Web views drawn inside the game window (Metal renderer only). GTK cannot draw into the SDL
//! window, so the page and a small bar (back, title, close) live in a GtkOffscreenWindow. After
//! GTK repaints it, `paint` hands the pixels to the in-game overlay, which composites them at
//! present. SDL's pointer and key events are turned into GDK events for it (`handle`).

use super::webview::{Api, G, Web, api, connect, take_list};
use super::*;
use std::ffi::{c_char, c_int};
use std::ptr::null_mut;
use std::sync::atomic::AtomicU32;

/// The bar's height in points, as Roblox's own title bar has it on macOS.
const BAR: f64 = 48.0;

/// The widgets of one embedded web view.
pub struct Panel {
    overlay: G,
    title: G,
    back: G,
    close: G,
    /// An open `<select>` list: (the GTK list, WebKit's menu).
    menu: Option<(G, G)>,
    /// Window pixels per point, and the GTK size last asked for.
    scale: f64,
    size: (c_int, c_int),
}

/// The panel on screen: which web view, and where it sits in window pixels.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    web: Id,
    window: Id,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// Window pixels per SDL coordinate, and per GTK coordinate.
    density: f64,
    /// Desktop scaling: pixels per CSS pixel.
    scale: f64,
    gtk: f64,
}
impl Shown {
    /// Whether a point in SDL's window coordinates is on the panel.
    fn inside(&self, x: f32, y: f32) -> bool {
        let (px, py) = (x as f64 * self.density - self.x as f64, y as f64 * self.density - self.y as f64);
        px >= 0.0 && py >= 0.0 && px < self.w as f64 && py < self.h as f64
    }
}
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
static DIRTY: AtomicBool = AtomicBool::new(false);
static STYLED: AtomicBool = AtomicBool::new(false);

/// Input state: the GDK window under the pointer, whether the last press went to the panel, and
/// the buttons held there.
static OVER: AtomicUsize = AtomicUsize::new(0);
static FOCUSED: AtomicBool = AtomicBool::new(false);
static HELD: AtomicU32 = AtomicU32::new(0);
/// The game's cursor while the pointer is over the panel: (its SDL cursor, whether it was visible).
static GAME_CURSOR: Mutex<Option<(usize, bool)>> = Mutex::new(None);
/// Keys whose press the panel took: it gets their release too.
static KEYS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

// ---- widgets --------------------------------------------------------------------------------

/// Builds the offscreen window around `view` and returns it.
pub(super) fn build(api: &Api, view: G, this: Id) -> (G, Panel) {
    style(api);
    unsafe {
        let window = (api.gtk_offscreen_window_new)();
        // Else GTK looks for a held Alt when the window gets the focus, and on X11 asks the server for the pointer in
        // a window that does not exist there: BadWindow, which ended the game at Roblox's login check (2026-12-23, i3).
        (api.gtk_window_set_mnemonic_modifier)(window, 0);
        let overlay = (api.gtk_overlay_new)();
        let column = (api.gtk_box_new)(1, 0);
        let bar = (api.gtk_box_new)(0, 0);
        (api.gtk_widget_set_name)(bar, c"starlight-bar".as_ptr());
        let back = (api.gtk_button_new_with_label)(c"‹".as_ptr());
        let title = (api.gtk_label_new)(c"Roblox".as_ptr());
        let close = (api.gtk_button_new_with_label)(c"✕".as_ptr());
        (api.gtk_label_set_ellipsize)(title, 3);
        (api.gtk_box_pack_start)(bar, back, 0, 0, 0);
        (api.gtk_box_pack_start)(bar, title, 1, 1, 0);
        (api.gtk_box_pack_start)(bar, close, 0, 0, 0);
        if !desktop() {
            (api.gtk_box_pack_start)(column, bar, 0, 0, 0); // a desktop program has its own windows around its pages
        }
        (api.gtk_box_pack_start)(column, view, 1, 1, 0);
        (api.gtk_container_add)(overlay, column);
        (api.gtk_container_add)(window, overlay);
        connect(api, back, c"clicked", on_back as *const (), this);
        connect(api, close, c"clicked", on_close as *const (), this);
        connect(api, window, c"damage-event", on_damage as *const (), 0);
        connect(api, view, c"context-menu", on_context_menu as *const (), 0);
        connect(api, view, c"show-option-menu", on_option_menu as *const (), this);
        connect(api, view, c"mouse-target-changed", on_target as *const (), 0);
        (window, Panel { overlay, title, back, close, menu: None, scale: 0.0, size: (0, 0) })
    }
}
/// The bar and the `<select>` list follow the system's light or dark theme, as Roblox's UI does.
fn style(api: &Api) {
    STYLED.store(true, Relaxed);
    let (bg, fg, line) = if dark_mode() { ("#191a1f", "#f7f7f8", "#393b42") } else { ("#ffffff", "#202227", "#d5d7dd") };
    let css = format!(
        "#starlight-bar, #starlight-menu {{ background: {bg}; color: {fg}; }}
         #starlight-bar {{ border-bottom: 1px solid {line}; }}
         #starlight-menu {{ border: 1px solid {line}; }}
         #starlight-bar button, #starlight-menu button {{ background: none; border: none; box-shadow: none; border-radius: 0; color: {fg}; text-shadow: none; }}
         #starlight-bar button:hover, #starlight-menu button:hover {{ background: alpha({fg}, 0.12); }}
         #starlight-bar button:disabled, #starlight-menu button:disabled {{ color: alpha({fg}, 0.35); }}"
    );
    unsafe {
        let provider = (api.gtk_css_provider_new)();
        (api.gtk_css_provider_load_from_data)(provider, css.as_ptr().cast(), css.len() as isize, null_mut());
        (api.gtk_style_context_add_provider_for_screen)((api.gdk_screen_get_default)(), provider, 800);
        // Pages ask GTK's setting (prefers-color-scheme), which may differ from the desktop's theme.
        // A GValue holding G_TYPE_BOOLEAN (5 << 2).
        let dark = [5u64 << 2, dark_mode() as u64, 0];
        (api.g_object_set_property)((api.gtk_settings_get_default)(), c"gtk-application-prefer-dark-theme".as_ptr(), dark.as_ptr().cast());
    }
}

/// The desktop switched between light and dark.
pub fn theme_changed() {
    // Only once a panel exists, shown or not: api() would load WebKitGTK.
    if STYLED.load(Relaxed) && let Some(api) = api() {
        style(api);
    }
}

extern "C" fn on_damage(_window: G, _event: G, _data: usize) -> c_int {
    DIRTY.store(true, Relaxed);
    0
}
extern "C" fn on_back(_button: G, this: usize) {
    if let (Some(api), Some(w)) = (api(), webview::web(this)) {
        unsafe { (api.webkit_web_view_go_back)(w.view) };
    }
}
extern "C" fn on_close(_button: G, this: usize) {
    webview::close(this);
}
/// No context menu: GTK would open it as a window of its own.
extern "C" fn on_context_menu(_view: G, _menu: G, _event: G, _hit: G, _data: usize) -> c_int {
    1
}
extern "C" fn on_target(_view: G, hit: G, _modifiers: u32, _data: usize) {
    let Some(api) = api() else { return };
    if GAME_CURSOR.lock().unwrap().is_none() {
        return;
    }
    let shape = unsafe {
        if (api.webkit_hit_test_result_context_is_link)(hit) != 0 {
            sdl::SYSTEM_CURSOR_POINTER
        } else if (api.webkit_hit_test_result_context_is_editable)(hit) != 0 {
            sdl::SYSTEM_CURSOR_TEXT
        } else {
            sdl::SYSTEM_CURSOR_DEFAULT
        }
    };
    static CURSORS: Mutex<[usize; 12]> = Mutex::new([0; 12]);
    let mut cursors = CURSORS.lock().unwrap();
    let cursor = &mut cursors[shape as usize];
    unsafe {
        if *cursor == 0 {
            *cursor = sdl::SDL_CreateSystemCursor(shape) as usize;
        }
        sdl::SDL_SetCursor(*cursor as *mut sdl::Cursor);
    }
}

// ---- <select> lists -------------------------------------------------------------------------

/// Item clicks carry (the web view, the item's index).
struct Choice(Id, u32);

/// A page opened a `<select>`: WebKit would pop up a GTK menu window, so list the options over the page.
extern "C" fn on_option_menu(view: G, menu: G, _event: G, rect: *const [c_int; 4], this: usize) -> c_int {
    let (Some(api), Some(w)) = (api(), webview::web(this)) else { return 0 };
    let Some(p) = w.panel.as_mut() else { return 0 };
    close_menu(api, p);
    let [x, y, width, height] = unsafe { *rect };
    unsafe {
        let bar = (api.gtk_widget_get_allocated_height)(p.overlay) - (api.gtk_widget_get_allocated_height)(view);
        let list = (api.gtk_box_new)(1, 0);
        let n = (api.webkit_option_menu_get_n_items)(menu);
        for i in 0..n {
            let item = (api.webkit_option_menu_get_item)(menu, i);
            let button = (api.gtk_button_new_with_label)((api.webkit_option_menu_item_get_label)(item));
            (api.gtk_widget_set_sensitive)(button, (api.webkit_option_menu_item_is_enabled)(item));
            // ponytail: one small leak per listed option (freed never); a destroy notify would fix it.
            connect(api, button, c"clicked", on_choice as *const (), Box::into_raw(Box::new(Choice(this, i))) as usize);
            (api.gtk_box_pack_start)(list, button, 0, 0, 0);
        }
        let scroller = (api.gtk_scrolled_window_new)(null_mut(), null_mut());
        (api.gtk_scrolled_window_set_policy)(scroller, 2, 1); // never sideways, downwards as needed
        (api.gtk_container_add)(scroller, list);
        (api.gtk_widget_set_name)(scroller, c"starlight-menu".as_ptr());
        // Below the control, or above it where there is more room.
        let (top, page) = (bar + y + height, (api.gtk_widget_get_allocated_height)(p.overlay));
        let want = (n as f64 * 34.0 * p.scale) as c_int + 2;
        let (below, above) = (page - top, bar + y);
        let (at, room) = if want <= below || below >= above { (top, below) } else { ((above - want).max(0), above) };
        (api.gtk_widget_set_size_request)(scroller, width.max((120.0 * p.scale) as c_int), want.min(room));
        (api.gtk_widget_set_halign)(scroller, 1);
        (api.gtk_widget_set_valign)(scroller, 1);
        (api.gtk_widget_set_margin_start)(scroller, x.max(0));
        (api.gtk_widget_set_margin_top)(scroller, at);
        (api.gtk_overlay_add_overlay)(p.overlay, scroller);
        (api.gtk_widget_show_all)(scroller);
        p.menu = Some((scroller, (api.g_object_ref)(menu)));
    }
    1
}
extern "C" fn on_choice(_button: G, choice: *const Choice) {
    let Choice(this, i) = unsafe { &*choice };
    let (Some(api), Some(w)) = (api(), webview::web(*this)) else { return };
    let Some(p) = w.panel.as_mut() else { return };
    if let Some((_, menu)) = p.menu {
        unsafe { (api.webkit_option_menu_activate_item)(menu, *i) };
    }
    close_menu(api, p);
}
fn close_menu(api: &Api, p: &mut Panel) {
    if let Some((list, menu)) = p.menu.take() {
        OVER.store(0, Relaxed); // it may be one of the list's windows
        unsafe {
            (api.webkit_option_menu_close)(menu);
            (api.g_object_unref)(menu);
            (api.gtk_widget_hide)(list); // destroyed with the panel: this may run inside one of its buttons' signals
        }
    }
}

// ---- layout and painting --------------------------------------------------------------------

/// Whether web views can be drawn inside the game window.
pub fn available() -> bool {
    crate::metal::enabled()
}
pub(super) fn set_title(api: &Api, w: &Web) {
    if let Some(p) = &w.panel {
        unsafe {
            let title = (api.webkit_web_view_get_title)(w.view);
            if !title.is_null() && *title != 0 {
                (api.gtk_label_set_text)(p.title, title);
            }
        }
    }
}

/// The panel's place in window pixels. Roblox's web view controller fills the window and insets its title bar and page
/// by constraints (its side navigation stays visible); a web view with no such controller covers the window.
fn place(this: Id) -> Option<Shown> {
    let window = match view_state(this).map(|v| v.window) {
        Some(w) if w != 0 => w,
        _ => app().key_window, // a debug web view, in no window
    };
    let st = window_state(window)?;
    let ancestors = std::iter::successors(Some(this), |&v| view_state(v).map(|v| v.superview).filter(|&s| s != 0));
    let insets = ancestors.into_iter().find_map(controls::insets).unwrap_or_default();
    let (mut ww, mut wh, mut pw, mut ph) = (0, 0, 0, 0);
    unsafe {
        sdl::SDL_GetWindowSize(st.sdl, &mut ww, &mut wh);
        sdl::SDL_GetWindowSizeInPixels(st.sdl, &mut pw, &mut ph);
    }
    if ww <= 0 || wh <= 0 || pw <= 0 || ph <= 0 {
        return None;
    }
    let density = pw as f64 / ww as f64;
    let point = density * point_scale();
    if desktop() {
        let r = desk::place(this);
        let px = |v: f64| (v * point).round() as i32;
        let (x, y) = (px(r.origin.x), px(st.frame.size.h - r.origin.y - r.size.h));
        return (r.size.w >= 1.0 && r.size.h >= 1.0).then(|| Shown { web: this, window, x, y, w: px(r.size.w), h: px(r.size.h), density, scale: point, gtk: 1.0 });
    }
    let [l, r, t, b] = insets.map(|v| (v * point).round() as i32);
    let (w, h) = (pw - l - r, ph - t - b);
    // Insets that leave no usable page: cover the window.
    let (x, y, w, h) = if l >= 0 && t >= 0 && w >= pw / 4 && h >= ph / 4 && l + w <= pw && t + h <= ph { (l, t, w, h) } else { (0, 0, pw, ph) };
    let display = unsafe { sdl::SDL_GetWindowDisplayScale(st.sdl) } as f64;
    Some(Shown { web: this, window, x, y, w, h, density, scale: if display > 0.0 { display } else { density }, gtk: 1.0 })
}

/// Called from the web view pump: sizes and paints the panel for `this`, or takes it off screen.
pub(super) fn update(api: &Api, this: Option<Id>) {
    flush_motion(MOTION_EVERY);
    let shown = this.and_then(place).and_then(|mut at| {
        let w = webview::web(at.web)?;
        let window = w.window;
        let p = w.panel.as_mut()?;
        unsafe {
            at.gtk = (api.gtk_widget_get_scale_factor)(window).max(1) as f64;
            let size = ((at.w as f64 / at.gtk).ceil() as c_int, (at.h as f64 / at.gtk).ceil() as c_int);
            // The page's own zoom does the desktop's scaling, so text stays sharp at any factor.
            let scale = at.scale / at.gtk;
            if scale != p.scale {
                p.scale = scale;
                (api.webkit_web_view_set_zoom_level)(w.view, scale);
                let bar = (BAR * scale).round() as c_int;
                for button in [p.back, p.close] {
                    (api.gtk_widget_set_size_request)(button, bar, bar);
                }
                font_size(api, scale);
            }
            if size != p.size {
                p.size = size;
                (api.gtk_widget_set_size_request)(window, size.0, size.1);
                (api.gtk_window_resize)(window, size.0, size.1);
                DIRTY.store(true, Relaxed);
            }
            (api.gtk_widget_set_sensitive)(p.back, (api.webkit_web_view_can_go_back)(w.view));
        }
        Some(at)
    });
    let before = std::mem::replace(&mut *SHOWN.lock().unwrap(), shown);
    if before.map(|s| s.web) != shown.map(|s| s.web) {
        OVER.store(0, Relaxed);
        HELD.store(0, Relaxed);
        FOCUSED.store(shown.is_some(), Relaxed);
        DIRTY.store(true, Relaxed);
        leave();
        if let Some(w) = shown.and_then(|s| webview::web(s.web)) {
            focus(api, w.window);
            unsafe { (api.gtk_widget_grab_focus)(w.view) };
        }
    }
    match shown {
        None if before.is_some() && !desktop() => crate::overlay::set_web(None),
        Some(at) if DIRTY.swap(false, Relaxed) || before != shown => {
            if let Some(w) = webview::web(at.web) {
                paint(api, w.window, &at);
                if desktop() {
                    return;
                }
                // An idle Roblox draws one frame per second, plus one for every pointer event: ask for the frame that
                // shows these pixels.
                let p = *MOUSE.lock().unwrap();
                moved_over_page(at.window, p);
            }
        }
        _ => {}
    }
}
fn font_size(api: &Api, scale: f64) {
    let css = format!("#starlight-bar, #starlight-menu {{ font-size: {:.0}px; }}", 15.0 * scale);
    unsafe {
        let provider = (api.gtk_css_provider_new)();
        (api.gtk_css_provider_load_from_data)(provider, css.as_ptr().cast(), css.len() as isize, null_mut());
        (api.gtk_style_context_add_provider_for_screen)((api.gdk_screen_get_default)(), provider, 801);
    }
}
/// Copies GTK's picture of the panel into an overlay image.
fn paint(api: &Api, window: G, at: &Shown) {
    let start = std::time::Instant::now();
    let mut pixels = vec![0u8; at.w as usize * at.h as usize * 4];
    unsafe {
        let from = (api.gtk_offscreen_window_get_surface)(window);
        if from.is_null() {
            return;
        }
        let to = (api.cairo_image_surface_create_for_data)(pixels.as_mut_ptr(), 0, at.w, at.h, at.w * 4);
        let cr = (api.cairo_create)(to);
        (api.cairo_scale)(cr, at.gtk, at.gtk);
        (api.cairo_set_source_surface)(cr, from, 0.0, 0.0);
        (api.cairo_paint)(cr);
        (api.cairo_destroy)(cr);
        (api.cairo_surface_destroy)(to);
    }
    if desktop() {
        return desk::show_page(at.web, pixels, at.w as usize, at.h as usize, at.scale);
    }
    crate::overlay::set_web(Some((pixels, at.w as u32, at.h as u32, at.x, at.y)));
    crate::overlay::lag::painted(start);
}

// ---- clipboard ------------------------------------------------------------------------------

// The desktop gives the clipboard only to a program with a focused window, which GTK does not have here: its windows are
// offscreen. So WebKit's GTK clipboard calls land in these functions (`build.rs` exports them, and the dynamic linker
// prefers the executable's), which use the game window's clipboard. Text only.

type GetFn = extern "C" fn(G, *mut SelectionData, u32, G);
type ClearFn = extern "C" fn(G, G);
/// GTK 3's private GtkSelectionData.
#[repr(C)]
pub struct SelectionData {
    selection: G,
    target: G,
    kind: G,
    format: c_int,
    data: *mut u8,
    length: c_int,
    display: G,
}
#[repr(C)]
pub struct TargetEntry {
    target: *const c_char,
    flags: u32,
    info: u32,
}
const UTF8: &std::ffi::CStr = c"UTF8_STRING";

/// Whether a call is about the clipboard (not the middle-click selection) of a web view drawn in the game window.
fn ours(api: &Api, clipboard: G) -> bool {
    available() && unsafe { (api.gtk_clipboard_get_selection)(clipboard) == (api.gdk_atom_intern)(c"CLIPBOARD".as_ptr(), 0) }
}
/// GTK's own function of that name.
macro_rules! gtk {
    ($name:literal as $t:ty) => {{
        static REAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let f = *REAL.get_or_init(|| unsafe { libc::dlsym(libc::dlopen(c"libgtk-3.so.0".as_ptr(), libc::RTLD_NOW), $name.as_ptr()) as usize });
        assert!(f != 0, "GTK has no {:?}", $name);
        unsafe { std::mem::transmute::<usize, $t>(f) }
    }};
}
#[unsafe(no_mangle)]
pub extern "C" fn gtk_clipboard_set_with_data(clipboard: G, targets: *const TargetEntry, n: u32, get: usize, clear: usize, data: G) -> c_int {
    let Some(api) = api().filter(|api| ours(api, clipboard)) else {
        return gtk!(c"gtk_clipboard_set_with_data" as extern "C" fn(G, *const TargetEntry, u32, usize, usize, G) -> c_int)(clipboard, targets, n, get, clear, data);
    };
    let entries = unsafe { std::slice::from_raw_parts(targets, n as usize) };
    if let Some(entry) = entries.iter().find(|e| unsafe { std::ffi::CStr::from_ptr(e.target) } == UTF8) {
        unsafe {
            let atom = |name: &std::ffi::CStr| (api.gdk_atom_intern)(name.as_ptr(), 0);
            let mut sd = SelectionData { selection: atom(c"CLIPBOARD"), target: atom(UTF8), kind: null_mut(), format: 0, data: null_mut(), length: -1, display: (api.gdk_display_get_default)() };
            std::mem::transmute::<usize, GetFn>(get)(clipboard, &mut sd, entry.info, data);
            let text = (api.gtk_selection_data_get_text)((&raw mut sd).cast());
            if !text.is_null() {
                sdl::SDL_SetClipboardText(text);
                (api.g_free)(text.cast());
            }
            (api.g_free)(sd.data.cast());
        }
    }
    // WebKit's data lives until the next copy, as GTK would keep it.
    static LAST: Mutex<Option<[usize; 3]>> = Mutex::new(None);
    let last = LAST.lock().unwrap().replace([clipboard as usize, clear, data as usize]);
    if let Some([clipboard, clear, data]) = last.filter(|l| l[1] != 0) {
        unsafe { std::mem::transmute::<usize, ClearFn>(clear)(clipboard as G, data as G) };
    }
    1
}
#[unsafe(no_mangle)]
pub extern "C" fn gtk_clipboard_request_text(clipboard: G, reply: extern "C" fn(G, *const c_char, G), data: G) {
    if !api().is_some_and(|api| ours(api, clipboard)) {
        return gtk!(c"gtk_clipboard_request_text" as extern "C" fn(G, extern "C" fn(G, *const c_char, G), G))(clipboard, reply, data);
    }
    let text = std::ffi::CString::new(textview::clipboard_text()).unwrap_or_default();
    reply(clipboard, if text.is_empty() { std::ptr::null() } else { text.as_ptr() }, data);
}
#[unsafe(no_mangle)]
pub extern "C" fn gtk_clipboard_request_targets(clipboard: G, reply: extern "C" fn(G, *const G, c_int, G), data: G) {
    let Some(api) = api().filter(|api| ours(api, clipboard)) else {
        return gtk!(c"gtk_clipboard_request_targets" as extern "C" fn(G, extern "C" fn(G, *const G, c_int, G), G))(clipboard, reply, data);
    };
    let atoms = [UTF8, c"text/plain;charset=utf-8", c"text/plain"].map(|name| unsafe { (api.gdk_atom_intern)(name.as_ptr(), 0) });
    let n = if textview::clipboard_text().is_empty() { 0 } else { atoms.len() };
    reply(clipboard, atoms.as_ptr(), n as c_int, data);
}
/// Anything but text (HTML, images): none.
#[unsafe(no_mangle)]
pub extern "C" fn gtk_clipboard_request_contents(clipboard: G, target: G, reply: extern "C" fn(G, *mut SelectionData, G), data: G) {
    let Some(api) = api().filter(|api| ours(api, clipboard)) else {
        return gtk!(c"gtk_clipboard_request_contents" as extern "C" fn(G, G, extern "C" fn(G, *mut SelectionData, G), G))(clipboard, target, reply, data);
    };
    let selection = unsafe { (api.gtk_clipboard_get_selection)(clipboard) };
    let mut none = SelectionData { selection, target, kind: null_mut(), format: 0, data: null_mut(), length: -1, display: unsafe { (api.gdk_display_get_default)() } };
    reply(clipboard, &mut none, data);
}
#[unsafe(no_mangle)]
pub extern "C" fn gtk_clipboard_request_uris(clipboard: G, reply: extern "C" fn(G, *const *const c_char, G), data: G) {
    if !api().is_some_and(|api| ours(api, clipboard)) {
        return gtk!(c"gtk_clipboard_request_uris" as extern "C" fn(G, extern "C" fn(G, *const *const c_char, G), G))(clipboard, reply, data);
    }
    reply(clipboard, std::ptr::null(), data);
}

// ---- input ----------------------------------------------------------------------------------

/// A GdkEvent being filled in (GTK 3's public struct layouts, by byte offset).
struct Gdk<'a> {
    api: &'a Api,
    event: *mut u8,
}
impl<'a> Gdk<'a> {
    fn new(api: &'a Api, kind: c_int, window: G) -> Self {
        let event = unsafe { (api.gdk_event_new)(kind) }.cast::<u8>();
        unsafe { (api.g_object_ref)(window) }; // gdk_event_free drops it
        Gdk { api, event }.put(8, window)
    }
    fn put<T>(self, offset: usize, value: T) -> Self {
        unsafe { self.event.add(offset).cast::<T>().write_unaligned(value) };
        self
    }
    fn device(self, keyboard: bool) -> Self {
        let api = self.api;
        unsafe {
            let seat = (api.gdk_display_get_default_seat)((api.gdk_display_get_default)());
            let device = if keyboard { (api.gdk_seat_get_keyboard)(seat) } else { (api.gdk_seat_get_pointer)(seat) };
            (api.gdk_event_set_device)(self.event.cast(), device);
        }
        self
    }
    fn send(self) {
        unsafe { (self.api.gtk_main_do_event)(self.event.cast()) };
    }
}
impl Drop for Gdk<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.gdk_event_free)(self.event.cast()) };
    }
}
fn time() -> u32 {
    (runloop::now() * 1000.0) as u32
}
pub fn shows(view: Id) -> bool {
    SHOWN.lock().unwrap().is_some_and(|at| at.web == view)
}
/// Whether typing goes to the page.
fn focused(at: &Shown) -> bool {
    if desktop() { super::w(at.window).first_responder == at.web } else { FOCUSED.load(Relaxed) }
}
/// Tells the offscreen window it has the keyboard focus (nobody else would).
fn focus(api: &Api, window: G) {
    unsafe {
        let gdk = (api.gtk_widget_get_window)(window);
        if !gdk.is_null() {
            let e = Gdk::new(api, 12, gdk).put(18, 1i16).device(true);
            (api.gtk_widget_send_focus_change)(window, e.event.cast());
        }
    }
}
/// The deepest GDK window at (x, y), and the point in its coordinates.
fn pick(api: &Api, mut window: G, mut x: f64, mut y: f64) -> (G, f64, f64) {
    unsafe {
        loop {
            let hit = take_list(api, (api.gdk_window_get_children)(window)).into_iter().find_map(|child| {
                let (mut cx, mut cy) = (0, 0);
                (api.gdk_window_get_position)(child, &mut cx, &mut cy);
                let (lx, ly) = (x - cx as f64, y - cy as f64);
                let inside = lx >= 0.0 && ly >= 0.0 && lx < (api.gdk_window_get_width)(child) as f64 && ly < (api.gdk_window_get_height)(child) as f64;
                (inside && (api.gdk_window_is_visible)(child) != 0).then_some((child, lx, ly))
            });
            match hit {
                Some((child, lx, ly)) => (window, x, y) = (child, lx, ly),
                None => return (window, x, y),
            }
        }
    }
}
/// GDK's modifier bits from SDL's, plus the buttons held.
fn state_bits() -> u32 {
    let mut m = unsafe { sdl::SDL_GetModState() };
    if m & 0x4000 != 0 {
        m &= !0x300; // AltGr types characters, it is not Alt
    }
    [(0x3, 1), (0x2000, 2), (0xC0, 4), (0x300, 8), (0xC00, 1 << 26)].iter().filter(|(bits, _)| m & bits != 0).fold(HELD.load(Relaxed) << 8, |a, (_, b)| a | b)
}
/// Moves the pointer to (x, y) in GTK coordinates: enter and leave, then motion.
fn motion(api: &Api, root: G, x: f64, y: f64) {
    let (window, lx, ly) = pick(api, root, x, y);
    let old = OVER.swap(window as usize, Relaxed) as G;
    let crossing = |kind: c_int, w: G| {
        Gdk::new(api, kind, w).put(32, time()).put(40, lx).put(48, ly).put(56, x).put(64, y).put(76, 3i32).put(84, state_bits()).device(false).send();
    };
    if old != window {
        if !old.is_null() {
            crossing(11, old);
        }
        crossing(10, window);
    }
    Gdk::new(api, 3, window).put(20, time()).put(24, lx).put(32, ly).put(48, state_bits()).put(64, x).put(72, y).device(false).send();
}
/// The game changes its cursor: while the pointer is over the page, that waits until it leaves. True when it waits.
pub fn hold_cursor(cursor: Option<*mut sdl::Cursor>, visible: Option<bool>) -> bool {
    let mut held = GAME_CURSOR.lock().unwrap();
    let Some((c, v)) = held.as_mut() else { return false };
    *c = cursor.map_or(*c, |new| new as usize);
    *v = visible.unwrap_or(*v);
    true
}
/// The pointer left the panel: the game gets its cursor back.
fn leave() {
    if let Some((cursor, visible)) = GAME_CURSOR.lock().unwrap().take() {
        unsafe {
            sdl::SDL_SetCursor(cursor as *mut sdl::Cursor);
            if !visible {
                sdl::SDL_HideCursor();
            }
        }
    }
}

/// Offers an SDL event to the panel; true when the panel took it (the game then sees pointer moves only).
pub fn handle(e: &sdl::Event, window: Id) -> bool {
    if e.kind() != sdl::EVENT_MOUSE_MOTION {
        flush_motion(0.0);
        return offer(e, window);
    }
    let Some(at) = *SHOWN.lock().unwrap() else { return false };
    if HELD.load(Relaxed) == 0 && (at.window != window || !at.inside(e.f32(28), e.f32(32)) || MOUSE_BUTTONS.load(Relaxed) != 0) {
        *MOTION.lock().unwrap() = None;
        leave();
        return false;
    }
    *MOTION.lock().unwrap() = Some((sdl::Event(e.0), window));
    flush_motion(MOTION_EVERY);
    true
}
/// The latest pointer move over the page, until it is passed on. A gaming mouse sends up to 8000 a second; handing each
/// to WebKit and Roblox left no time to draw the page.
static MOTION: Mutex<Option<(sdl::Event, Id)>> = Mutex::new(None);
const MOTION_EVERY: f64 = 0.006;
/// Passes the last pointer move on, unless one went less than `every` seconds ago.
fn flush_motion(every: f64) {
    static LAST: Mutex<f64> = Mutex::new(0.0);
    let now = runloop::now();
    {
        let mut last = LAST.lock().unwrap();
        if now - *last < every {
            return; // `update` passes it on
        }
        *last = now;
    }
    let Some((e, window)) = MOTION.lock().unwrap().take() else { return };
    if offer(&e, window) && HELD.load(Relaxed) == 0 && !desktop() {
        let p = *MOUSE.lock().unwrap();
        moved_over_page(window, p);
    }
}
fn offer(e: &sdl::Event, window: Id) -> bool {
    let Some(at) = SHOWN.lock().unwrap().filter(|at| at.window == window) else { return false };
    let (Some(api), Some(w)) = (api(), webview::web(at.web)) else { return false };
    let root = unsafe { (api.gtk_widget_get_window)(w.window) };
    if root.is_null() {
        return false;
    }
    let to_gtk = |x: f32, y: f32| ((x as f64 * at.density - at.x as f64) / at.gtk, (y as f64 * at.density - at.y as f64) / at.gtk);
    let inside = |x: f32, y: f32| at.inside(x, y);
    match e.kind() {
        sdl::EVENT_MOUSE_MOTION => {
            let (x, y) = (e.f32(28), e.f32(32));
            if HELD.load(Relaxed) == 0 {
                let k = point_scale();
                *MOUSE.lock().unwrap() = Point { x: x as f64 / k, y: if desktop() { super::w(window).frame.size.h } else { sync_size(window) } - y as f64 / k };
            }
            if GAME_CURSOR.lock().unwrap().is_none() {
                unsafe {
                    *GAME_CURSOR.lock().unwrap() = Some((sdl::SDL_GetCursor() as usize, sdl::SDL_CursorVisible()));
                    sdl::SDL_SetCursor(sdl::SDL_GetDefaultCursor());
                    sdl::SDL_ShowCursor();
                }
            }
            let (x, y) = to_gtk(x, y);
            motion(api, root, x, y);
            true
        }
        sdl::EVENT_MOUSE_BUTTON_DOWN | sdl::EVENT_MOUSE_BUTTON_UP => {
            let (button, down, clicks) = (e.0[24], e.0[25] != 0, e.0[26]);
            let (sx, sy) = (e.f32(28), e.f32(32));
            let bit = 1u32 << (button.clamp(1, 5) - 1);
            if down {
                FOCUSED.store(inside(sx, sy), Relaxed);
                if !inside(sx, sy) {
                    return false;
                }
            } else if HELD.load(Relaxed) & bit == 0 {
                return false; // pressed in the game
            }
            let (x, y) = to_gtk(sx, sy);
            motion(api, root, x, y);
            let (target, lx, ly) = pick(api, root, x, y);
            // A press outside an open <select> list closes the list.
            if down && let Some(p) = w.panel.as_mut() && let Some((list, _)) = p.menu {
                let mut in_list = false;
                let list_window = unsafe { (api.gtk_widget_get_window)(list) };
                let (mut cx, mut cy) = (0, 0);
                unsafe {
                    (api.gdk_window_get_position)(list_window, &mut cx, &mut cy);
                    let (dx, dy) = (x - cx as f64, y - cy as f64);
                    in_list |= dx >= 0.0 && dy >= 0.0 && dx < (api.gdk_window_get_width)(list_window) as f64 && dy < (api.gdk_window_get_height)(list_window) as f64;
                }
                if !in_list {
                    close_menu(api, p);
                    return true;
                }
            }
            // GDK: 4 press, 5 double, 6 triple, 7 release. GDK sends the plain press before a double or triple one.
            let send = |kind: c_int| {
                Gdk::new(api, kind, target).put(20, time()).put(24, lx).put(32, ly).put(48, state_bits()).put(52, button as u32).put(64, x).put(72, y).device(false).send();
            };
            if down {
                send(4);
                if clicks == 2 || clicks == 3 {
                    send(clicks as c_int + 3);
                }
                HELD.fetch_or(bit, Relaxed);
            } else {
                send(7);
                HELD.fetch_and(!bit, Relaxed);
            }
            true
        }
        sdl::EVENT_MOUSE_WHEEL => {
            let (sx, sy) = (e.f32(36), e.f32(40));
            if !inside(sx, sy) {
                return false;
            }
            let (x, y) = to_gtk(sx, sy);
            let (target, lx, ly) = pick(api, root, x, y);
            let k = if e.u32(32) == 1 { -1.0 } else { 1.0 };
            let (dx, dy) = (e.f32(24) as f64 * k, -e.f32(28) as f64 * k);
            crate::overlay::lag::input();
            Gdk::new(api, 31, target).put(20, time()).put(24, lx).put(32, ly).put(40, state_bits()).put(44, 4i32).put(56, x).put(64, y).put(72, dx).put(80, dy).device(false).send();
            true
        }
        sdl::EVENT_KEY_DOWN | sdl::EVENT_KEY_UP => {
            let (scancode, down) = (e.u32(24), e.0[36] != 0);
            const F11: u32 = 68;
            {
                let mut keys = KEYS.lock().unwrap();
                let held = keys.iter().position(|&k| k == scancode);
                if down {
                    // F11 (full screen) stays the game's, as do Starlight's own keys.
                    if !focused(&at) || scancode == F11 || crate::overlay::is_hotkey(scancode, e.u16(32)) {
                        return false;
                    }
                    if held.is_none() {
                        keys.push(scancode);
                    }
                } else if let Some(i) = held {
                    keys.remove(i);
                } else {
                    return false; // pressed in the game
                }
            }
            let key = super::typed_key(scancode, e.u16(32));
            let keyval = keyval(scancode).unwrap_or_else(|| unsafe { (api.gdk_unicode_to_keyval)(key) });
            Gdk::new(api, if down { 8 } else { 9 }, root).put(20, time()).put(24, state_bits()).put(28, keyval).put(48, keycode(api, keyval)).device(true).send();
            true
        }
        _ => false,
    }
}
/// The key that types `keyval` on GTK's keyboard map, as (hardware code, group): GTK matches shortcuts (Ctrl+C) by it.
fn keycode(api: &Api, keyval: u32) -> [u8; 3] {
    let (mut keys, mut n) = (std::ptr::null_mut::<[u32; 3]>(), 0);
    unsafe {
        if (api.gdk_keymap_get_entries_for_keyval)((api.gdk_keymap_get_for_display)((api.gdk_display_get_default)()), keyval, &mut keys, &mut n) == 0 || n < 1 {
            return [0; 3];
        }
        let [code, group, _level] = *keys;
        (api.g_free)(keys.cast());
        let [lo, hi] = (code as u16).to_le_bytes();
        [lo, hi, group as u8]
    }
}
/// X11 key symbols for SDL scancodes that type no character.
fn keyval(scancode: u32) -> Option<u32> {
    Some(match scancode {
        40 => 0xFF0D,                          // return
        88 => 0xFF8D,                          // keypad enter
        41 => 0xFF1B,                          // escape
        42 => 0xFF08,                          // backspace
        43 => 0xFF09,                          // tab
        57 => 0xFFE5,                          // caps lock
        58..=69 => 0xFFBE + scancode - 58,     // F1..F12
        73 => 0xFF63,                          // insert
        74 => 0xFF50,                          // home
        75 => 0xFF55,                          // page up
        76 => 0xFFFF,                          // delete
        77 => 0xFF57,                          // end
        78 => 0xFF56,                          // page down
        79 => 0xFF53,                          // right
        80 => 0xFF51,                          // left
        81 => 0xFF54,                          // down
        82 => 0xFF52,                          // up
        224 => 0xFFE3,                         // left control, shift, alt, super
        225 => 0xFFE1,
        226 => 0xFFE9,
        227 => 0xFFEB,
        228 => 0xFFE4,                         // right control, shift, alt, super
        229 => 0xFFE2,
        230 => 0xFFEA,
        231 => 0xFFEC,
        _ => return None,
    })
}

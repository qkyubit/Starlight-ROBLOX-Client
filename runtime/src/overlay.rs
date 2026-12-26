//! In-game overlay: what Starlight draws over Roblox's frame at present time (toasts and a stats panel, in the
//! launcher's theme colours; a hotkey hides it). This module
//! holds the state and rasterises it with cairo (system library, dlopen'd); the renderers composite the image
//! (`metal::overlay` for Metal). Nothing here runs per frame unless something is shown.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A rasterised overlay element: premultiplied BGRA (cairo ARGB32 on little-endian), placed at (x, y) in
/// window pixels. `generation` changes whenever the pixels do; `slot` says which element it is (toast, stats, web page).
pub struct Image {
    pub pixels: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub x: i32,
    pub y: i32,
    pub generation: u64,
    pub slot: usize,
}
pub const SLOTS: usize = 3;
const TOAST: usize = 0;
const STATS: usize = 1;
pub const WEB: usize = 2;

/// A raster kept for reuse: (generation, window size, image).
type Raster = (u64, (u32, u32), Arc<Image>);

struct Toast {
    text: String,
    shown: Instant,
    duration: Duration,
}

#[derive(Default)]
struct State {
    toast: Option<Toast>,
    generation: u64,
    /// The last raster of the toast and the stats.
    cached: [Option<Raster>; 2],
    /// Present times of the last second (stats only).
    frames: std::collections::VecDeque<Instant>,
    /// The same for the pictures the window got: twice as many with frame generation, else empty.
    shown: std::collections::VecDeque<Instant>,
    /// Stats rows (label, value) and when they were last rebuilt.
    rows: Vec<(String, String)>,
    rows_at: Option<Instant>,
    /// What the launcher reports: ping (ms) and the server's location.
    ping: Option<u32>,
    server: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State {
    toast: None, generation: 0, cached: [None, None], frames: std::collections::VecDeque::new(), shown: std::collections::VecDeque::new(), rows: Vec::new(),
    rows_at: None, ping: None, server: None,
});
/// Hidden with the hotkey (`STARLIGHT_OVERLAY_KEY`, default F7): nothing is drawn, toasts included.
static VISIBLE: AtomicBool = AtomicBool::new(true);
const FADE: f32 = 0.25;

/// Shows `text` at the top centre for `secs` seconds (replacing any toast showing).
pub fn toast(text: &str, secs: f32) {
    let mut s = STATE.lock().unwrap();
    s.generation += 1;
    s.toast = Some(Toast { text: text.to_owned(), shown: Instant::now(), duration: Duration::from_secs_f32(secs.max(0.5)) });
}

/// The stats the panel shows, from `STARLIGHT_OVERLAY_STATS` (comma-separated: fps, frametime, ping, server, memory;
/// empty or unset: no panel).
fn stats_wanted() -> &'static [String] {
    static W: OnceLock<Vec<String>> = OnceLock::new();
    W.get_or_init(|| std::env::var("STARLIGHT_OVERLAY_STATS").unwrap_or_default().split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect())
}

/// Called at every present: frame times for the stats panel (nothing when it is off or hidden).
pub fn frame() {
    if stats_wanted().is_empty() || !VISIBLE.load(Relaxed) {
        return;
    }
    tick(&mut STATE.lock().unwrap().frames);
}
/// With frame generation: called for every picture the window gets.
pub fn shown() {
    if !stats_wanted().is_empty() && VISIBLE.load(Relaxed) {
        tick(&mut STATE.lock().unwrap().shown);
    }
}
fn tick(times: &mut std::collections::VecDeque<Instant>) {
    let now = Instant::now();
    times.push_back(now);
    while times.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
        times.pop_front();
    }
}

/// Until when a rejoin the launcher offers (region toast) stands: meanwhile its key goes to the launcher, not the game.
static OFFER: Mutex<Option<Instant>> = Mutex::new(None);
fn offered() -> bool {
    OFFER.lock().unwrap().is_some_and(|t| Instant::now() < t)
}

/// Starlight's keys, as SDL key names with Ctrl, Shift, Alt, Super ("F7", "Insert", "Ctrl+Shift+O"):
/// `STARLIGHT_OVERLAY_KEY` (default F7) shows or hides the overlay; `STARLIGHT_REJOIN_KEY` (default F8) takes a rejoin
/// the launcher offers; `STARLIGHT_EFFECTS_KEY` (default F6) asks it for the next effects profile. True when this key event is one of them: the game never sees it.
pub fn key(scancode: u32, sdl_mods: u16, down: bool) -> bool {
    let keys = hotkeys();
    let held = held(sdl_mods);
    let is = |k: Option<(u32, u16)>| k == Some((scancode, held));
    if is(keys[1]) && offered() {
        if down && OFFER.lock().unwrap().take().is_some() {
            notify(r#"{"rejoin":true}"#);
            toast("Rejoining…", 3.0);
        }
        return true;
    }
    if is(keys[2]) && crate::metal::enabled() {
        if down {
            notify(r#"{"effects_key":true}"#);
        }
        return true;
    }
    // F9 (dev builds, STARLIGHT_DEBUG_METAL): cycle the upscaler live, to tell which stage a broken picture comes from.
    if cfg!(feature = "dev") && scancode == 66 && held == 0 && crate::metal::debug() {
        if down {
            let mode = crate::metal::cycle_upscaler();
            eprintln!("starlight-rt: upscaler mode: {mode}");
            toast(&format!("Upscaler: {mode}"), 3.0);
        }
        return true;
    }
    // F10, likewise: who makes frame generation's pictures.
    if cfg!(feature = "dev") && scancode == 67 && held == 0 && crate::metal::debug() && let Some(maker) = (if down { crate::metal::cycle_frame_generation() } else { None }) {
        eprintln!("starlight-rt: frame generation: {maker}");
        toast(&format!("Frame generation: {maker}"), 3.0);
        return true;
    }
    if !is(keys[0]) {
        return false;
    }
    if down {
        let shown = !VISIBLE.fetch_xor(true, Relaxed);
        let mut s = STATE.lock().unwrap();
        s.frames.clear();
        s.shown.clear();
        s.rows_at = None;
        drop(s);
        eprintln!("starlight-rt: overlay {}", if shown { "shown" } else { "hidden" });
    }
    true
}
fn hotkeys() -> &'static [Option<(u32, u16)>; 3] {
    static KEYS: OnceLock<[Option<(u32, u16)>; 3]> = OnceLock::new();
    KEYS.get_or_init(|| {
        let spec = |var: &str, default: &str| parse_key(&std::env::var(var).unwrap_or_else(|_| default.into()));
        [spec("STARLIGHT_OVERLAY_KEY", "F7"), spec("STARLIGHT_REJOIN_KEY", "F8"), spec("STARLIGHT_EFFECTS_KEY", "F6")]
    })
}
/// Shift 0x3, Ctrl 0xC0, Alt 0x300, Super 0xC00: either side counts.
fn held(sdl_mods: u16) -> u16 {
    [0x3u16, 0xC0, 0x300, 0xC00].iter().fold(0, |m, &bits| m | if sdl_mods & bits != 0 { bits } else { 0 })
}
/// Whether this is one of Starlight's keys.
pub fn is_hotkey(scancode: u32, sdl_mods: u16) -> bool {
    hotkeys().contains(&Some((scancode, held(sdl_mods))))
}
fn parse_key(spec: &str) -> Option<(u32, u16)> {
    let mut mods = 0u16;
    let mut code = None;
    for part in spec.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "shift" => mods |= 0x3,
            "ctrl" | "control" => mods |= 0xC0,
            "alt" => mods |= 0x300,
            "super" | "meta" | "win" => mods |= 0xC00,
            _ => {
                let name = CString::new(part).ok()?;
                code = Some(unsafe { crate::appkit::sdl::SDL_GetScancodeFromName(name.as_ptr()) }).filter(|&c| c != 0);
            }
        }
    }
    if code.is_none() && !spec.is_empty() {
        eprintln!("starlight-rt: overlay: unknown hotkey {spec:?}");
    }
    Some((code?, mods))
}

/// Overlay colours from the launcher's theme (`STARLIGHT_OVERLAY_THEME`: "bg=#101634,fg=#e9ecff,dim=#9aa3c7,
/// a1=#a68bff,a2=#5fb0ff"); the launcher's default theme otherwise.
struct Theme {
    bg: [f64; 3],
    fg: [f64; 3],
    dim: [f64; 3],
    a1: [f64; 3],
    a2: [f64; 3],
}
fn theme() -> &'static Theme {
    static T: OnceLock<Theme> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Theme { bg: hex("#101634").unwrap(), fg: hex("#e9ecff").unwrap(), dim: hex("#9aa3c7").unwrap(), a1: hex("#a68bff").unwrap(), a2: hex("#5fb0ff").unwrap() };
        for (k, v) in std::env::var("STARLIGHT_OVERLAY_THEME").unwrap_or_default().split(',').filter_map(|kv| kv.split_once('=')) {
            let Some(c) = hex(v.trim()) else { continue };
            match k.trim() {
                "bg" => t.bg = c,
                "fg" => t.fg = c,
                "dim" => t.dim = c,
                "a1" => t.a1 = c,
                "a2" => t.a2 = c,
                _ => {}
            }
        }
        t
    })
}
fn hex(s: &str) -> Option<[f64; 3]> {
    let h = s.strip_prefix('#')?;
    let h: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.get(..6)?.to_owned() };
    let v = u32::from_str_radix(&h, 16).ok()?;
    Some([(v >> 16 & 255) as f64 / 255.0, (v >> 8 & 255) as f64 / 255.0, (v & 255) as f64 / 255.0])
}

/// STARLIGHT_DEBUG_WEBVIEW: the page panel's delays, in ms, printed every 2 s: input event to page pixels, to the
/// frame that shows them, and what copying and uploading the pixels cost.
pub mod lag {
    use std::sync::Mutex;
    use std::time::Instant;
    /// The oldest input the page has not answered yet, then the one its last pixels answer.
    static INPUT: Mutex<[Option<Instant>; 2]> = Mutex::new([None; 2]);
    static SAMPLES: Mutex<[Vec<f32>; 5]> = Mutex::new([const { Vec::new() }; 5]);
    pub fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        cfg!(feature = "dev") && *ON.get_or_init(|| std::env::var_os("STARLIGHT_DEBUG_WEBVIEW").is_some())
    }
    pub fn gtk(start: Instant) {
        if on() && start.elapsed().as_micros() > 500 {
            add(4, start);
        }
    }
    fn add(kind: usize, since: Instant) {
        SAMPLES.lock().unwrap()[kind].push(since.elapsed().as_secs_f32() * 1000.0);
    }
    pub fn input() {
        if on() {
            INPUT.lock().unwrap()[0].get_or_insert_with(Instant::now);
        }
    }
    pub fn painted(start: Instant) {
        if !on() {
            return;
        }
        add(2, start);
        let mut input = INPUT.lock().unwrap();
        if let Some(at) = input[0].take() {
            add(0, at);
            input[1].get_or_insert(at);
        }
    }
    pub fn uploaded(start: Instant) {
        if !on() {
            return;
        }
        add(3, start);
        if let Some(at) = INPUT.lock().unwrap()[1].take() {
            add(1, at);
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap();
        if last.get_or_insert_with(Instant::now).elapsed().as_secs() >= 2 {
            *last = None;
            let line: Vec<String> = SAMPLES.lock().unwrap().iter_mut().zip(["input to pixels", "input to frame", "copy", "upload", "GTK"]).map(|(s, name)| {
                s.sort_by(f32::total_cmp);
                let at = |q: f32| s.get((s.len() as f32 * q) as usize).copied().unwrap_or(0.0);
                let out = format!("{name} {:.1}/{:.1} (n={})", at(0.5), at(0.95), s.len());
                s.clear();
                out
            }).collect();
            eprintln!("starlight-rt: page lag ms, median/p95: {}", line.join(", "));
        }
    }
}

static WEB_PAGE: Mutex<Option<Arc<Image>>> = Mutex::new(None);
/// The web page panel (`appkit::webpanel`): its pixels (as in `Image`), size and place. None takes it off screen.
pub fn set_web(page: Option<(Vec<u8>, u32, u32, i32, i32)>) {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    let generation = GENERATION.fetch_add(1, Relaxed);
    let gone = page.is_none();
    *WEB_PAGE.lock().unwrap() = page.map(|(pixels, w, h, x, y)| Arc::new(Image { pixels, w, h, x, y, generation, slot: WEB }));
    if gone {
        crate::metal::overlay_forget(WEB);
    }
}

/// What to draw over a `w`×`h` frame now, each with its opacity (toasts fade in and out).
pub fn current(w: u32, h: u32) -> Vec<(Arc<Image>, f32)> {
    let mut out: Vec<(Arc<Image>, f32)> = WEB_PAGE.lock().unwrap().iter().map(|page| (page.clone(), 1.0)).collect();
    if !VISIBLE.load(Relaxed) {
        return out;
    }
    let mut s = STATE.lock().unwrap();
    if let Some(t) = s.toast.as_ref() {
        let age = t.shown.elapsed().as_secs_f32();
        let left = t.duration.as_secs_f32() - age;
        if left <= 0.0 {
            s.toast = None;
            s.cached[TOAST] = None;
        } else {
            let opacity = (age / FADE).min(left / FADE).min(1.0);
            let text = t.text.clone();
            if let Some(img) = cached(&mut s, TOAST, w, h, |g| render_panel(&[(String::new(), text)], w, h, g, TOAST, Anchor::Top)) {
                out.push((img, opacity));
            }
        }
    }
    if !stats_wanted().is_empty() {
        if s.rows_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            let rows = stats_rows(&s);
            if rows != s.rows {
                s.rows = rows;
                s.generation += 1;
            }
            s.rows_at = Some(Instant::now());
        }
        let rows = s.rows.clone();
        if !rows.is_empty() && let Some(img) = cached(&mut s, STATS, w, h, |g| render_panel(&rows, w, h, g, STATS, anchor())) {
            out.push((img, 1.0));
        }
    }
    out
}

fn cached(s: &mut State, slot: usize, w: u32, h: u32, render: impl FnOnce(u64) -> Option<Image>) -> Option<Arc<Image>> {
    let generation = s.generation;
    if let Some((g, size, img)) = &s.cached[slot]
        && *g == generation
        && *size == (w, h)
    {
        return Some(img.clone());
    }
    let img = Arc::new(render(generation)?);
    s.cached[slot] = Some((generation, (w, h), img.clone()));
    Some(img)
}

fn stats_rows(s: &State) -> Vec<(String, String)> {
    let count = |times: &std::collections::VecDeque<Instant>| match (times.front(), times.back()) {
        (Some(a), Some(b)) if times.len() > 1 => (times.len(), b.duration_since(*a).as_secs_f64()),
        _ => (0, 0.0),
    };
    let ((n, span), (all, all_span)) = (count(&s.frames), count(&s.shown));
    let mut rows = Vec::new();
    for want in stats_wanted() {
        let row = match want.as_str() {
            // Frame generation: what Roblox draws, then what the screen gets.
            "fps" if span > 0.0 && all as f64 > n as f64 * 1.2 && s.shown.back().is_some_and(|t| t.elapsed() < Duration::from_millis(500)) =>
                ("FPS", format!("{:.0} / {:.0}", (n - 1) as f64 / span, (all - 1) as f64 / all_span)),
            "fps" => ("FPS", if span > 0.0 { format!("{:.0}", (n - 1) as f64 / span) } else { "…".into() }),
            "frametime" => ("Frame", if span > 0.0 { format!("{:.2} ms", span * 1000.0 / (n - 1) as f64) } else { "…".into() }),
            "ping" => ("Ping", s.ping.map_or("…".into(), |p| format!("{p} ms"))),
            "server" => ("Server", s.server.clone().unwrap_or_else(|| "…".into())),
            "memory" => ("Memory", resident().map_or("?".into(), |b| format!("{:.1} GB", b as f64 / 1e9))),
            _ => continue,
        };
        rows.push((row.0.to_owned(), row.1));
    }
    rows
}

/// Resident memory of this process in bytes.
fn resident() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    Some(statm.split_whitespace().nth(1)?.parse::<u64>().ok()? * 4096)
}

#[derive(Clone, Copy)]
enum Anchor {
    Top,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
/// `STARLIGHT_OVERLAY_POS`: top-left (default), top-right, bottom-left, bottom-right.
fn anchor() -> Anchor {
    match std::env::var("STARLIGHT_OVERLAY_POS").as_deref() {
        Ok("top-right") => Anchor::TopRight,
        Ok("bottom-left") => Anchor::BottomLeft,
        Ok("bottom-right") => Anchor::BottomRight,
        _ => Anchor::TopLeft,
    }
}

// ---- cairo ------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Default)]
struct TextExtents {
    x_bearing: f64,
    y_bearing: f64,
    width: f64,
    height: f64,
    x_advance: f64,
    y_advance: f64,
}

#[allow(clippy::type_complexity)]
struct Cairo {
    surface_create: extern "C" fn(c_int, c_int, c_int) -> *mut c_void,
    create: extern "C" fn(*mut c_void) -> *mut c_void,
    select_font_face: extern "C" fn(*mut c_void, *const c_char, c_int, c_int),
    set_font_size: extern "C" fn(*mut c_void, f64),
    text_extents: extern "C" fn(*mut c_void, *const c_char, *mut TextExtents),
    set_source_rgba: extern "C" fn(*mut c_void, f64, f64, f64, f64),
    new_sub_path: extern "C" fn(*mut c_void),
    arc: extern "C" fn(*mut c_void, f64, f64, f64, f64, f64),
    close_path: extern "C" fn(*mut c_void),
    fill: extern "C" fn(*mut c_void),
    move_to: extern "C" fn(*mut c_void, f64, f64),
    line_to: extern "C" fn(*mut c_void, f64, f64),
    scale: extern "C" fn(*mut c_void, f64, f64),
    show_text: extern "C" fn(*mut c_void, *const c_char),
    flush: extern "C" fn(*mut c_void),
    data: extern "C" fn(*mut c_void) -> *const u8,
    pattern_linear: extern "C" fn(f64, f64, f64, f64) -> *mut c_void,
    stop: extern "C" fn(*mut c_void, f64, f64, f64, f64),
    set_source: extern "C" fn(*mut c_void, *mut c_void),
    pattern_destroy: extern "C" fn(*mut c_void),
    set_line_width: extern "C" fn(*mut c_void, f64),
    stroke: extern "C" fn(*mut c_void),
    stride: extern "C" fn(*mut c_void) -> c_int,
    destroy: extern "C" fn(*mut c_void),
    surface_destroy: extern "C" fn(*mut c_void),
}

// Each transmute's target is the Cairo field it initialises.
#[allow(clippy::missing_transmute_annotations)]
fn cairo() -> Option<&'static Cairo> {
    static C: OnceLock<Option<Cairo>> = OnceLock::new();
    C.get_or_init(|| unsafe {
        let lib = libc::dlopen(c"libcairo.so.2".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {
            eprintln!("starlight-rt: overlay: libcairo.so.2 not found");
            return None;
        }
        macro_rules! f {
            ($name:literal) => {{
                let p = libc::dlsym(lib, concat!($name, "\0").as_ptr().cast());
                if p.is_null() {
                    eprintln!("starlight-rt: overlay: {} missing", $name);
                    return None;
                }
                std::mem::transmute::<*mut c_void, _>(p)
            }};
        }
        Some(Cairo {
            surface_create: f!("cairo_image_surface_create"),
            create: f!("cairo_create"),
            select_font_face: f!("cairo_select_font_face"),
            set_font_size: f!("cairo_set_font_size"),
            text_extents: f!("cairo_text_extents"),
            set_source_rgba: f!("cairo_set_source_rgba"),
            new_sub_path: f!("cairo_new_sub_path"),
            arc: f!("cairo_arc"),
            close_path: f!("cairo_close_path"),
            fill: f!("cairo_fill"),
            move_to: f!("cairo_move_to"),
            line_to: f!("cairo_line_to"),
            scale: f!("cairo_scale"),
            show_text: f!("cairo_show_text"),
            flush: f!("cairo_surface_flush"),
            data: f!("cairo_image_surface_get_data"),
            pattern_linear: f!("cairo_pattern_create_linear"),
            stop: f!("cairo_pattern_add_color_stop_rgb"),
            set_source: f!("cairo_set_source"),
            pattern_destroy: f!("cairo_pattern_destroy"),
            set_line_width: f!("cairo_set_line_width"),
            stroke: f!("cairo_stroke"),
            stride: f!("cairo_image_surface_get_stride"),
            destroy: f!("cairo_destroy"),
            surface_destroy: f!("cairo_surface_destroy"),
        })
    })
    .as_ref()
}

/// Simple drawing for the menus of desktop mode, in points.
pub struct Brush {
    c: &'static Cairo,
    cr: *mut c_void,
    size: f64,
}
pub type Rgba = [f64; 4];
impl Brush {
    fn text_of(&self, text: &str) -> CString {
        (self.c.select_font_face)(self.cr, c"sans-serif".as_ptr(), 0, 0);
        (self.c.set_font_size)(self.cr, self.size);
        CString::new(text.replace('\0', "")).unwrap()
    }
    pub fn width(&self, text: &str) -> f64 {
        let mut e = TextExtents::default();
        (self.c.text_extents)(self.cr, self.text_of(text).as_ptr(), &mut e);
        e.x_advance
    }
    fn colour(&self, [r, g, b, a]: Rgba) {
        (self.c.set_source_rgba)(self.cr, r, g, b, a);
    }
    pub fn text(&self, x: f64, baseline: f64, text: &str, colour: Rgba) {
        let text = self.text_of(text);
        self.colour(colour);
        (self.c.move_to)(self.cr, x, baseline);
        (self.c.show_text)(self.cr, text.as_ptr());
    }
    /// A filled rectangle with round corners.
    pub fn block(&self, x: f64, y: f64, w: f64, h: f64, r: f64, colour: Rgba) {
        let (c, cr, quarter) = (self.c, self.cr, std::f64::consts::FRAC_PI_2);
        (c.new_sub_path)(cr);
        for (i, (cx, cy)) in [(x + w - r, y + r), (x + w - r, y + h - r), (x + r, y + h - r), (x + r, y + r)].into_iter().enumerate() {
            (c.arc)(cr, cx, cy, r, (i as f64 - 1.0) * quarter, i as f64 * quarter);
        }
        (c.close_path)(cr);
        self.colour(colour);
        (c.fill)(cr);
    }
    /// A line through these points.
    pub fn line(&self, points: &[(f64, f64)], wide: f64, colour: Rgba) {
        for (i, &(x, y)) in points.iter().enumerate() {
            if i == 0 { (self.c.move_to)(self.cr, x, y) } else { (self.c.line_to)(self.cr, x, y) }
        }
        self.colour(colour);
        (self.c.set_line_width)(self.cr, wide);
        (self.c.stroke)(self.cr);
    }
}
/// Draws a picture of `w` x `h` pixels, `scale` of them to a point; text is `size` points. Rows without gaps, blue first.
pub fn draw<T>(w: u32, h: u32, scale: f64, size: f64, how: impl FnOnce(&Brush) -> T) -> Option<(Vec<u8>, T)> {
    let c = cairo()?;
    let surface = (c.surface_create)(0, w as c_int, h as c_int);
    let cr = (c.create)(surface);
    (c.scale)(cr, scale, scale);
    let result = how(&Brush { c, cr, size });
    (c.flush)(surface);
    let (stride, data) = ((c.stride)(surface) as usize, (c.data)(surface));
    let pixels = (0..h as usize).flat_map(|y| unsafe { std::slice::from_raw_parts(data.add(y * stride), w as usize * 4) }).copied().collect();
    (c.destroy)(cr);
    (c.surface_destroy)(surface);
    Some((pixels, result))
}

/// A rounded panel in the theme's colours: an accent bar (the launcher's gradient) on the left, then rows of a dim
/// label and a bold value (a toast is one row without a label). Placed by `anchor` in a `w`×`h` window.
fn render_panel(rows: &[(String, String)], w: u32, h: u32, generation: u64, slot: usize, anchor: Anchor) -> Option<Image> {
    let c = cairo()?;
    let t = theme();
    let toast = matches!(anchor, Anchor::Top);
    let size = if toast { (h as f64 / 50.0).clamp(14.0, 48.0) } else { (h as f64 / 72.0).clamp(12.0, 32.0) };
    let pad = (size * 0.6).round();
    let bar = (size * 0.22).round().max(3.0);
    let line = (size * 1.35).round();
    let cells: Vec<(CString, CString)> = rows.iter()
        .filter_map(|(l, v)| Some((CString::new(l.replace('\0', "")).ok()?, CString::new(v.replace('\0', "")).ok()?)))
        .collect();
    let font = |cr: *mut c_void, bold: bool| {
        (c.select_font_face)(cr, c"sans-serif".as_ptr(), 0, bold as c_int);
        (c.set_font_size)(cr, size);
    };
    let advance = |cr: *mut c_void, text: &CString, bold: bool| {
        font(cr, bold);
        let mut e = TextExtents::default();
        (c.text_extents)(cr, text.as_ptr(), &mut e);
        e.x_advance
    };
    // Measure on a 1×1 surface, then draw on one that fits.
    let probe = (c.surface_create)(0, 1, 1);
    let cr = (c.create)(probe);
    let label_w = cells.iter().map(|(l, _)| advance(cr, l, false)).fold(0.0, f64::max);
    let gap = if label_w > 0.0 { size * 0.7 } else { 0.0 };
    let value_w = cells.iter().map(|(_, v)| advance(cr, v, true)).fold(0.0, f64::max);
    (c.destroy)(cr);
    (c.surface_destroy)(probe);
    let pw = ((bar + 2.0 * pad + label_w + gap + value_w).ceil() as u32).min(w.max(1));
    let ph = ((cells.len() as f64 * line + 2.0 * pad - (line - size * 1.15)).ceil() as u32).min(h.max(1));
    let surface = (c.surface_create)(0, pw as c_int, ph as c_int); // CAIRO_FORMAT_ARGB32
    let cr = (c.create)(surface);
    let pi = std::f64::consts::PI;
    let rounded = |x: f64, y: f64, rw: f64, rh: f64, r: f64| {
        (c.new_sub_path)(cr);
        (c.arc)(cr, x + rw - r, y + r, r, -pi / 2.0, 0.0);
        (c.arc)(cr, x + rw - r, y + rh - r, r, 0.0, pi / 2.0);
        (c.arc)(cr, x + r, y + rh - r, r, pi / 2.0, pi);
        (c.arc)(cr, x + r, y + r, r, pi, 1.5 * pi);
        (c.close_path)(cr);
    };
    let (fw, fh) = (pw as f64, ph as f64);
    let r = (size * 0.7).min(fh / 2.0);
    rounded(0.5, 0.5, fw - 1.0, fh - 1.0, r);
    (c.set_source_rgba)(cr, t.bg[0], t.bg[1], t.bg[2], 0.86);
    (c.fill)(cr);
    rounded(0.5, 0.5, fw - 1.0, fh - 1.0, r);
    (c.set_source_rgba)(cr, t.fg[0], t.fg[1], t.fg[2], 0.10);
    (c.set_line_width)(cr, 1.0);
    (c.stroke)(cr);
    // Accent bar: the launcher's diagonal gradient, run top to bottom.
    let g = (c.pattern_linear)(0.0, pad * 0.6, 0.0, fh - pad * 0.6);
    (c.stop)(g, 0.0, t.a1[0], t.a1[1], t.a1[2]);
    (c.stop)(g, 1.0, t.a2[0], t.a2[1], t.a2[2]);
    rounded(pad * 0.6, pad * 0.6, bar, fh - pad * 1.2, bar / 2.0);
    (c.set_source)(cr, g);
    (c.fill)(cr);
    (c.pattern_destroy)(g);
    let x0 = pad * 0.6 + bar + pad * 0.8;
    for (i, (label, value)) in cells.iter().enumerate() {
        let baseline = pad + i as f64 * line + size * 0.95;
        if label_w > 0.0 {
            font(cr, false);
            (c.set_source_rgba)(cr, t.dim[0], t.dim[1], t.dim[2], 1.0);
            (c.move_to)(cr, x0, baseline);
            (c.show_text)(cr, label.as_ptr());
        }
        font(cr, true);
        (c.set_source_rgba)(cr, t.fg[0], t.fg[1], t.fg[2], 1.0);
        (c.move_to)(cr, x0 + label_w + gap, baseline);
        (c.show_text)(cr, value.as_ptr());
    }
    (c.flush)(surface);
    let stride = (c.stride)(surface) as usize;
    let data = (c.data)(surface);
    let mut pixels = Vec::with_capacity(pw as usize * ph as usize * 4);
    for y in 0..ph as usize {
        pixels.extend_from_slice(unsafe { std::slice::from_raw_parts(data.add(y * stride), pw as usize * 4) });
    }
    (c.destroy)(cr);
    (c.surface_destroy)(surface);
    // Corners keep clear of Roblox's top bar (about 1/14 of the height) and the window edge.
    let m = (h as f64 / 60.0).round() as i32;
    let top = (h as f64 / 14.0) as i32;
    let (pw_i, ph_i, w_i, h_i) = (pw as i32, ph as i32, w as i32, h as i32);
    let (x, y) = match anchor {
        Anchor::Top => ((w_i - pw_i) / 2, (h as f64 / 30.0) as i32),
        Anchor::TopLeft => (m, top),
        Anchor::TopRight => (w_i - pw_i - m, top),
        Anchor::BottomLeft => (m, h_i - ph_i - m),
        Anchor::BottomRight => (w_i - pw_i - m, h_i - ph_i - m),
    };
    Some(Image { pixels, w: pw, h: ph, x, y, generation, slot })
}

// ---- control channel ----------------------------------------------------------------------------

/// The launcher's control socket ($STARLIGHT_CONTROL, a Unix stream socket path): JSON lines such as
/// `{"toast": {"text": "...", "secs": 5}}`, `{"stats": {"server": "Frankfurt, DE"}}`, `{"rejoin_offer": 15}` (seconds),
/// `{"effects": …}` (see `metal::effects`). A host thread reads it; nothing here touches guest state.
pub fn start_control() {
    let Some(path) = std::env::var_os("STARLIGHT_CONTROL") else { return };
    let spawned = std::thread::Builder::new().name("sl-control".into()).spawn(move || {
        use std::io::BufRead;
        let Ok(stream) = std::os::unix::net::UnixStream::connect(&path) else {
            eprintln!("starlight-rt: control socket {} unavailable", path.to_string_lossy());
            return;
        };
        *OUT.lock().unwrap() = stream.try_clone().ok();
        for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
            handle(&line);
        }
    });
    if let Err(e) = spawned {
        eprintln!("starlight-rt: control thread: {e}");
    }
}

static OUT: Mutex<Option<std::os::unix::net::UnixStream>> = Mutex::new(None);

/// Sends one JSON line to the launcher (if it gave us a control socket).
pub fn notify(json: &str) {
    use std::io::Write;
    if let Some(s) = OUT.lock().unwrap().as_mut() {
        let _ = writeln!(s, "{json}");
    }
}

/// There is something to see: the launcher's loading popup can go.
pub fn first_picture() {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| notify(r#"{"first_frame":true}"#));
}

fn handle(line: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        eprintln!("starlight-rt: control: not JSON: {line}");
        return;
    };
    if v.get("quit").and_then(|q| q.as_bool()) == Some(true) {
        // As if the user quit: the event loop calls -[NSApplication terminate:] and Roblox exits normally.
        let mut e = crate::appkit::sdl::Event([0; 128]);
        e.0[..4].copy_from_slice(&crate::appkit::sdl::EVENT_QUIT.to_le_bytes());
        unsafe { crate::appkit::sdl::SDL_PushEvent(&mut e) };
    }
    if let Some(secs) = v.get("rejoin_offer").and_then(|o| o.as_f64()) {
        *OFFER.lock().unwrap() = (secs > 0.0).then(|| Instant::now() + Duration::from_secs_f64(secs));
    }
    if let Some(st) = v.get("stats") {
        let mut s = STATE.lock().unwrap();
        if let Some(p) = st.get("ping") {
            s.ping = p.as_u64().map(|p| p as u32);
        }
        if let Some(sv) = st.get("server") {
            s.server = sv.as_str().map(str::to_owned);
        }
        s.rows_at = None;
    }
    if let Some(what) = v.get("open").and_then(|o| o.as_str()).map(str::to_owned) {
        crate::appkit::runloop::run_on_main(move || crate::appkit::deliver_url(&what));
    }
    if let Some(e) = v.get("effects") {
        crate::metal::effects::set(e);
    }
    if let Some(t) = v.get("toast") {
        let text = t.get("text").and_then(|x| x.as_str()).unwrap_or_default();
        let secs = t.get("secs").and_then(|x| x.as_f64()).unwrap_or(5.0) as f32;
        toast(text, secs);
    }
}

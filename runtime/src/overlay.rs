//! In-game overlay: what Starlight draws over Roblox's frame at present time (toasts now; stats later). This module
//! holds the state and rasterises it with cairo (system library, dlopen'd); the renderers composite the image
//! (`metal::overlay` for Metal). Nothing here runs per frame unless something is shown.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A rasterised overlay element: premultiplied BGRA (cairo ARGB32 on little-endian), placed at (x, y) in
/// window pixels. `generation` changes whenever the pixels do.
pub struct Image {
    pub pixels: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub x: i32,
    pub y: i32,
    pub generation: u64,
}

struct Toast {
    text: String,
    shown: Instant,
    duration: Duration,
}

#[derive(Default)]
struct State {
    toast: Option<Toast>,
    generation: u64,
    /// The last raster: (generation, window size, image).
    cached: Option<(u64, (u32, u32), Arc<Image>)>,
}

static STATE: Mutex<State> = Mutex::new(State { toast: None, generation: 0, cached: None });
const FADE: f32 = 0.25;

/// Shows `text` at the top centre for `secs` seconds (replacing any toast showing).
pub fn toast(text: &str, secs: f32) {
    let mut s = STATE.lock().unwrap();
    s.generation += 1;
    s.toast = Some(Toast { text: text.to_owned(), shown: Instant::now(), duration: Duration::from_secs_f32(secs.max(0.5)) });
}

/// What to draw over a `w`×`h` frame now, with its opacity (fades in and out), or None.
pub fn current(w: u32, h: u32) -> Option<(Arc<Image>, f32)> {
    let mut s = STATE.lock().unwrap();
    let t = s.toast.as_ref()?;
    let age = t.shown.elapsed().as_secs_f32();
    let left = t.duration.as_secs_f32() - age;
    if left <= 0.0 {
        s.toast = None;
        s.cached = None;
        return None;
    }
    let opacity = (age / FADE).min(left / FADE).min(1.0);
    let generation = s.generation;
    if let Some((g, size, img)) = &s.cached
        && *g == generation
        && *size == (w, h)
    {
        return Some((img.clone(), opacity));
    }
    let img = Arc::new(render_toast(&t.text, w, h, generation)?);
    s.cached = Some((generation, (w, h), img.clone()));
    Some((img, opacity))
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
    show_text: extern "C" fn(*mut c_void, *const c_char),
    flush: extern "C" fn(*mut c_void),
    data: extern "C" fn(*mut c_void) -> *const u8,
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
            show_text: f!("cairo_show_text"),
            flush: f!("cairo_surface_flush"),
            data: f!("cairo_image_surface_get_data"),
            stride: f!("cairo_image_surface_get_stride"),
            destroy: f!("cairo_destroy"),
            surface_destroy: f!("cairo_surface_destroy"),
        })
    })
    .as_ref()
}

/// A rounded dark panel with one line of white text, at the top centre of a `w`×`h` window.
fn render_toast(text: &str, w: u32, h: u32, generation: u64) -> Option<Image> {
    let c = cairo()?;
    let text = CString::new(text.replace('\0', "")).ok()?;
    let size = (h as f64 / 50.0).clamp(14.0, 48.0);
    let pad = (size * 0.6).round();
    let measure = |cr: *mut c_void| {
        (c.select_font_face)(cr, c"sans-serif".as_ptr(), 0, 1); // normal slant, bold
        (c.set_font_size)(cr, size);
        let mut e = TextExtents::default();
        (c.text_extents)(cr, text.as_ptr(), &mut e);
        e
    };
    // Measure on a 1×1 surface, then draw on one that fits.
    let probe = (c.surface_create)(0, 1, 1);
    let cr = (c.create)(probe);
    let e = measure(cr);
    (c.destroy)(cr);
    (c.surface_destroy)(probe);
    let pw = ((e.x_advance + 2.0 * pad).ceil() as u32).min(w.max(1));
    let ph = ((size * 1.25 + 2.0 * pad).ceil() as u32).min(h.max(1));
    let surface = (c.surface_create)(0, pw as c_int, ph as c_int); // CAIRO_FORMAT_ARGB32
    let cr = (c.create)(surface);
    let (fw, fh, r) = (pw as f64, ph as f64, (ph as f64 / 3.0).min(16.0));
    (c.new_sub_path)(cr);
    let pi = std::f64::consts::PI;
    (c.arc)(cr, fw - r, r, r, -pi / 2.0, 0.0);
    (c.arc)(cr, fw - r, fh - r, r, 0.0, pi / 2.0);
    (c.arc)(cr, r, fh - r, r, pi / 2.0, pi);
    (c.arc)(cr, r, r, r, pi, 1.5 * pi);
    (c.close_path)(cr);
    (c.set_source_rgba)(cr, 0.08, 0.08, 0.1, 0.78);
    (c.fill)(cr);
    let e = measure(cr);
    (c.set_source_rgba)(cr, 1.0, 1.0, 1.0, 1.0);
    (c.move_to)(cr, pad - e.x_bearing, (fh - e.height) / 2.0 - e.y_bearing);
    (c.show_text)(cr, text.as_ptr());
    (c.flush)(surface);
    let stride = (c.stride)(surface) as usize;
    let data = (c.data)(surface);
    let mut pixels = Vec::with_capacity(pw as usize * ph as usize * 4);
    for y in 0..ph as usize {
        pixels.extend_from_slice(unsafe { std::slice::from_raw_parts(data.add(y * stride), pw as usize * 4) });
    }
    (c.destroy)(cr);
    (c.surface_destroy)(surface);
    let x = (w as i32 - pw as i32) / 2;
    let y = (h as f64 / 30.0) as i32;
    Some(Image { pixels, w: pw, h: ph, x, y, generation })
}

// ---- control channel ----------------------------------------------------------------------------

/// The launcher's control socket ($STARLIGHT_CONTROL, a Unix stream socket path): JSON lines such as
/// `{"toast": {"text": "...", "secs": 5}}`. A host thread reads it; nothing here touches guest state.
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
    if let Some(t) = v.get("toast") {
        let text = t.get("text").and_then(|x| x.as_str()).unwrap_or_default();
        let secs = t.get("secs").and_then(|x| x.as_f64()).unwrap_or(5.0) as f32;
        toast(text, secs);
    }
}

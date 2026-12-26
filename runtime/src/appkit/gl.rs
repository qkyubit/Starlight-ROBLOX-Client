//! NSOpenGLContext on EGL (through SDL3), and OpenGL symbols straight from the host driver.
//!
//! gl* calls have the same SysV ABI on macOS and Linux, so the guest's OpenGL imports and
//! dlsym lookups get the host's own functions (libOpenGL's GLVND dispatch, or the driver's
//! entry point via eglGetProcAddress): nothing of ours sits in the GL call path.

use super::{Id, Rect, Sel, sdl, view_state, window_state};
use crate::objc::*;
use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;

// ---- symbols --------------------------------------------------------------------------------

fn host_lib(name: &CStr) -> usize {
    unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) as usize }
}

/// A host GL function for a guest symbol name (with or without the leading underscore).
pub fn gl_symbol(symbol: &str) -> Option<usize> {
    static LIBGL: OnceLock<usize> = OnceLock::new();
    static EGL_GET_PROC: OnceLock<usize> = OnceLock::new();
    let name = symbol.strip_prefix('_').unwrap_or(symbol);
    if !name.starts_with("gl") {
        return None;
    }
    let libgl = *LIBGL.get_or_init(|| {
        let l = host_lib(c"libOpenGL.so.0");
        if l != 0 { l } else { host_lib(c"libGL.so.1") }
    });
    let find = |n: &str| -> Option<usize> {
        let c = CString::new(n).ok()?;
        let p = unsafe { libc::dlsym(libgl as *mut c_void, c.as_ptr()) } as usize;
        if p != 0 {
            return Some(p);
        }
        let get = *EGL_GET_PROC.get_or_init(|| {
            let egl = host_lib(c"libEGL.so.1");
            unsafe { libc::dlsym(egl as *mut c_void, c"eglGetProcAddress".as_ptr()) as usize }
        });
        if get == 0 {
            return None;
        }
        let f: extern "C" fn(*const c_char) -> usize = unsafe { std::mem::transmute(get) };
        let p = f(c.as_ptr());
        (p != 0).then_some(p)
    };
    if name == "glShaderSource" {
        REAL_SHADER_SOURCE.get_or_init(|| find(name).unwrap_or(0));
        return Some(shader_source as *const () as usize);
    }
    // macOS-only *APPLE vertex-array entry points are the core functions under another name.
    find(name).or_else(|| name.strip_suffix("APPLE").and_then(find))
}

// ---- GLSL: accept what Apple's compiler accepts ---------------------------------------------

static REAL_SHADER_SOURCE: OnceLock<usize> = OnceLock::new();

/// Apple's GLSL compiler allows implicit int-to-uint conversions in any version; NVIDIA's (and
/// the spec) only from GLSL 4.00 or with ARB_gpu_shader5, so Roblox's terrain and grass shaders
/// failed to compile. Shaders declaring an older `#version` get that extension enabled. Runs at
/// shader creation only, never per frame.
fn lenient_glsl(source: &str) -> Option<String> {
    let version_line = source.lines().find(|l| l.trim_start().starts_with("#version"))?;
    let version: u32 = version_line.split_whitespace().nth(1)?.parse().ok()?;
    if version >= 400 || source.contains("GL_ARB_gpu_shader5") {
        return None;
    }
    let at = source.find(version_line)? + version_line.len();
    Some(format!("{}\n#extension GL_ARB_gpu_shader5 : enable{}", &source[..at], &source[at..]))
}
extern "C" fn shader_source(shader: u32, count: i32, strings: *const *const c_char, lengths: *const i32) {
    let real: extern "C" fn(u32, i32, *const *const c_char, *const i32) = unsafe { std::mem::transmute(*REAL_SHADER_SOURCE.get().unwrap()) };
    let mut full = Vec::new();
    for i in 0..count.max(0) as usize {
        let p = unsafe { *strings.add(i) };
        if p.is_null() {
            continue;
        }
        let given = if lengths.is_null() { -1 } else { unsafe { *lengths.add(i) } };
        let len = if given < 0 { unsafe { CStr::from_ptr(p) }.to_bytes().len() } else { given as usize };
        full.extend_from_slice(unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) });
    }
    match std::str::from_utf8(&full).ok().and_then(lenient_glsl) {
        Some(fixed) => {
            let c = CString::new(fixed).unwrap_or_default();
            real(shader, 1, &c.as_ptr(), std::ptr::null());
        }
        None => real(shader, count, strings, lengths),
    }
}

// ---- NSOpenGLPixelFormat --------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Format {
    profile: u32,
    color: i32,
    alpha: i32,
    depth: i32,
    stencil: i32,
    samples: i32,
    double: bool,
}

/// NSOpenGLPixelFormatAttribute list, zero-terminated. Attributes with a value: ColorSize 8,
/// AlphaSize 11, DepthSize 12, StencilSize 13, AccumSize 14, SampleBuffers 55, Samples 56,
/// RendererID 70, ScreenMask 84, OpenGLProfile 99; the rest are flags (DoubleBuffer 5, ...).
fn parse_attributes(mut p: *const u32) -> Format {
    let mut f = Format { profile: 0x1000, ..Default::default() };
    unsafe {
        while !p.is_null() && *p != 0 {
            let a = *p;
            let value = |p: *const u32| *p.add(1);
            match a {
                5 => f.double = true,
                8 => f.color = value(p) as i32,
                11 => f.alpha = value(p) as i32,
                12 => f.depth = value(p) as i32,
                13 => f.stencil = value(p) as i32,
                56 => f.samples = value(p) as i32,
                99 => f.profile = value(p),
                _ => {}
            }
            p = p.add(if matches!(a, 8 | 11 | 12 | 13 | 14 | 55 | 56 | 70 | 84 | 99) { 2 } else { 1 });
        }
    }
    f
}

extern "C" fn pf_init(this: Id, _: Sel, attrs: *const u32) -> Id {
    set_state(this, parse_attributes(attrs));
    this
}
extern "C" fn pf_get_values(this: Id, _: Sel, out: *mut i32, attribute: u32, _screen: i32) {
    let f = state::<Format>(this).copied().unwrap_or_default();
    let v = match attribute {
        5 => f.double as i32,
        8 => f.color,
        11 => f.alpha,
        12 => f.depth,
        13 => f.stencil,
        56 => f.samples,
        99 => f.profile as i32,
        _ => 0,
    };
    unsafe { *out = v };
}

// ---- NSOpenGLContext ------------------------------------------------------------------------

struct Context {
    sdl: sdl::GlContext,
    window: *mut sdl::Window,
    view: Id,
    format: Format,
    share: Id,
    swap_interval: i32,
}

thread_local! {
    static CURRENT: Cell<Id> = const { Cell::new(0) };
}

fn ctx(this: Id) -> &'static mut Context {
    state::<Context>(this).expect("not an NSOpenGLContext we created")
}

/// The user's vsync setting wins over the game's swap interval. OpenGL knows only waiting (fifo) and not waiting.
fn swap_interval(requested: i32) -> i32 {
    static OVERRIDE: OnceLock<Option<i32>> = OnceLock::new();
    OVERRIDE.get_or_init(|| std::env::var("STARLIGHT_VSYNC").ok().map(|v| (v == "fifo") as i32)).unwrap_or(requested)
}

/// A hidden window for contexts made current before they have a view.
fn dummy_window() -> *mut sdl::Window {
    static DUMMY: OnceLock<usize> = OnceLock::new();
    *DUMMY.get_or_init(|| unsafe { sdl::SDL_CreateWindow(c"starlight-gl".as_ptr(), 16, 16, sdl::WINDOW_OPENGL | sdl::WINDOW_HIDDEN) as usize }) as *mut sdl::Window
}

fn create(this: Id) {
    let c = ctx(this);
    if !c.sdl.is_null() {
        return;
    }
    if c.window.is_null() {
        c.window = dummy_window();
    }
    let f = c.format;
    unsafe {
        sdl::SDL_GL_ResetAttributes();
        if f.profile >= 0x3200 {
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_MAJOR_VERSION, 4);
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_MINOR_VERSION, 1);
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_PROFILE_MASK, sdl::GL_CONTEXT_PROFILE_CORE);
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_FLAGS, sdl::GL_CONTEXT_FORWARD_COMPATIBLE_FLAG);
        } else {
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_MAJOR_VERSION, 2);
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_MINOR_VERSION, 1);
            sdl::SDL_GL_SetAttribute(sdl::GL_CONTEXT_PROFILE_MASK, sdl::GL_CONTEXT_PROFILE_COMPATIBILITY);
        }
        sdl::SDL_GL_SetAttribute(sdl::GL_DOUBLEBUFFER, 1);
        sdl::SDL_GL_SetAttribute(sdl::GL_RED_SIZE, 8);
        sdl::SDL_GL_SetAttribute(sdl::GL_GREEN_SIZE, 8);
        sdl::SDL_GL_SetAttribute(sdl::GL_BLUE_SIZE, 8);
        sdl::SDL_GL_SetAttribute(sdl::GL_ALPHA_SIZE, f.alpha.max(0));
        sdl::SDL_GL_SetAttribute(sdl::GL_DEPTH_SIZE, f.depth.max(0));
        sdl::SDL_GL_SetAttribute(sdl::GL_STENCIL_SIZE, f.stencil.max(0));
        if f.samples > 0 {
            sdl::SDL_GL_SetAttribute(sdl::GL_MULTISAMPLEBUFFERS, 1);
            sdl::SDL_GL_SetAttribute(sdl::GL_MULTISAMPLESAMPLES, f.samples);
        }
        let share = c.share;
        if share != 0 && !ctx(share).sdl.is_null() {
            sdl::SDL_GL_MakeCurrent(ctx(share).window, ctx(share).sdl);
            sdl::SDL_GL_SetAttribute(sdl::GL_SHARE_WITH_CURRENT_CONTEXT, 1);
        }
        c.sdl = sdl::SDL_GL_CreateContext(c.window);
        if c.sdl.is_null() {
            eprintln!("starlight-rt: GL context: {}", sdl::error());
            return;
        }
        sdl::SDL_GL_SetSwapInterval(swap_interval(c.swap_interval));
    }
}

extern "C" fn ctx_init(this: Id, _: Sel, format: Id, share: Id) -> Id {
    let f = state::<Format>(format).copied().unwrap_or_default();
    set_state(this, Context { sdl: std::ptr::null_mut(), window: std::ptr::null_mut(), view: 0, format: f, share, swap_interval: 1 });
    this
}
extern "C" fn ctx_set_view(this: Id, _: Sel, view: Id) {
    let window = view_state(view).map_or(0, |v| v.window);
    let c = ctx(this);
    c.view = view;
    if let Some(w) = window_state(window) {
        c.window = w.sdl;
        if !c.sdl.is_null() && CURRENT.with(|cur| cur.get()) == this {
            unsafe { sdl::SDL_GL_MakeCurrent(c.window, c.sdl) };
        }
    }
}
extern "C" fn ctx_view(this: Id, _: Sel) -> Id {
    ctx(this).view
}
/// SDL_GL_MakeCurrent believes its own record of the current context, but other EGL users on
/// this thread (WebKitGTK) switch the real one behind SDL's back, and SDL then reports success
/// without switching. Ask EGL, and call eglMakeCurrent directly when it disagrees.
fn make_current(window: *mut sdl::Window, context: sdl::GlContext) {
    static EGL_CURRENT: OnceLock<usize> = OnceLock::new();
    // SDL opens libEGL privately: look EGL functions up through SDL, not the global namespace.
    let get = *EGL_CURRENT.get_or_init(|| unsafe { sdl::SDL_EGL_GetProcAddress(c"eglGetCurrentContext".as_ptr()) as usize });
    unsafe {
        sdl::SDL_GL_MakeCurrent(window, context);
        if get != 0 && !context.is_null() {
            let current: extern "C" fn() -> sdl::GlContext = std::mem::transmute(get);
            if current() != context {
                // SDL kept its cached answer: switch in EGL directly, with SDL's display and surface.
                egl_make_current(window, context);
            }
        }
    }
}
/// The same trap for the windows' pictures, which SDL draws with contexts of its own (`desk::paint`): without this they go
/// nowhere after a web page has drawn, until another window's turn makes SDL switch. SDL forgets its record here.
pub fn let_sdl_switch() {
    let get = unsafe { sdl::SDL_EGL_GetProcAddress(c"eglGetCurrentContext".as_ptr()) };
    if get.is_null() {
        return; // before the first picture SDL has not loaded EGL
    }
    let current: extern "C" fn() -> sdl::GlContext = unsafe { std::mem::transmute(get) };
    unsafe {
        let believed = sdl::SDL_GL_GetCurrentContext();
        if !believed.is_null() && current() != believed {
            sdl::SDL_GL_MakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
        }
    }
}
fn egl_make_current(window: *mut sdl::Window, context: sdl::GlContext) -> bool {
    unsafe {
        let mk = sdl::SDL_EGL_GetProcAddress(c"eglMakeCurrent".as_ptr());
        if mk.is_null() {
            return false;
        }
        let mk: extern "C" fn(*mut c_void, *mut c_void, *mut c_void, sdl::GlContext) -> u32 = std::mem::transmute(mk);
        let surface = sdl::SDL_EGL_GetWindowSurface(window);
        mk(sdl::SDL_EGL_GetCurrentDisplay(), surface, surface, context) != 0
    }
}
extern "C" fn ctx_make_current(this: Id, _: Sel) {
    create(this);
    let c = ctx(this);
    make_current(c.window, c.sdl);
    CURRENT.with(|cur| cur.set(this));
}
/// Makes the calling thread's NSOpenGLContext current again in EGL: other GL users on the
/// main thread (WebKitGTK) leave their own context current behind.
pub fn restore_current() {
    let cur = CURRENT.with(|cur| cur.get());
    if cur != 0 && !ctx(cur).sdl.is_null() {
        make_current(ctx(cur).window, ctx(cur).sdl);
    }
}
extern "C" fn ctx_clear_current(_cls: Id, _: Sel) {
    let cur = CURRENT.with(|cur| cur.replace(0));
    if cur != 0 {
        unsafe { sdl::SDL_GL_MakeCurrent(ctx(cur).window, std::ptr::null_mut()) };
    }
}
extern "C" fn ctx_current(_cls: Id, _: Sel) -> Id {
    CURRENT.with(|cur| cur.get())
}
extern "C" fn ctx_flush(this: Id, _: Sel) {
    frame_hooks(ctx(this).window);
    unsafe { sdl::SDL_GL_SwapWindow(ctx(this).window) };
}

/// STARLIGHT_FPS=1: every 5 s, the presented frame rate and frame-time spread (GL and Metal presents call it).
/// Called once per presented frame by both renderers.
pub fn fps_tick(n: u64) {
    crate::overlay::first_picture();
    crate::overlay::frame();
    static WINDOW_START: std::sync::Mutex<Option<(f64, u64)>> = std::sync::Mutex::new(None);
    // Frame intervals (ms) of the current 5 s window, and the previous present time.
    static INTERVALS: std::sync::Mutex<(Vec<f32>, f64)> = std::sync::Mutex::new((Vec::new(), 0.0));
    static FPS: OnceLock<bool> = OnceLock::new();
    if *FPS.get_or_init(|| std::env::var_os("STARLIGHT_FPS").is_some()) {
        let t = super::runloop::now();
        let mut w = WINDOW_START.lock().unwrap();
        let (start, base) = *w.get_or_insert((t, n));
        let mut iv = INTERVALS.lock().unwrap();
        if iv.1 > 0.0 {
            let ms = ((t - iv.1) * 1000.0) as f32;
            iv.0.push(ms);
        }
        iv.1 = t;
        if t - start >= 5.0 {
            // Average rate, then the frame-time spread: stutters show as p99/max far above median.
            let v = &mut iv.0;
            v.sort_by(f32::total_cmp);
            let at = |q: f64| v.get(((v.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0.0);
            let long = v.iter().filter(|&&x| x > 2.0 * at(0.5)).count();
            eprintln!(
                "starlight-rt: {:.1} fps, frame ms median {:.2} p99 {:.2} max {:.2}, {long} frames over 2x median",
                (n - base) as f64 / (t - start), at(0.5), at(0.99), at(1.0)
            );
            v.clear();
            *w = Some((t, n));
        }
    }
}

/// Debug hooks, off unless set: STARLIGHT_FPS=1 prints presented frames per second;
/// STARLIGHT_DUMP_FRAME=N writes frame N's back buffer to $STARLIGHT_DUMP_PATH (PPM);
/// STARLIGHT_DUMP_AT=S writes the first frame presented S seconds after the first one.
fn frame_hooks(window: *mut sdl::Window) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static DUMP: OnceLock<Option<u64>> = OnceLock::new();
    static DUMP_AT: OnceLock<Option<f64>> = OnceLock::new();
    static FIRST: OnceLock<f64> = OnceLock::new();
    static DUMPED_AT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let n = FRAMES.fetch_add(1, Relaxed) + 1;
    let first = *FIRST.get_or_init(super::runloop::now);
    let due_at = DUMP_AT.get_or_init(|| if cfg!(feature = "dev") { std::env::var("STARLIGHT_DUMP_AT").ok().and_then(|v| v.parse().ok()) } else { None })
        .is_some_and(|at| super::runloop::now() - first >= at && !DUMPED_AT.swap(true, Relaxed));
    fps_tick(n);
    if due_at || *DUMP.get_or_init(|| if cfg!(feature = "dev") { std::env::var("STARLIGHT_DUMP_FRAME").ok().and_then(|v| v.parse().ok()) } else { None }) == Some(n) {
        let (mut w, mut h) = (0, 0);
        unsafe { sdl::SDL_GetWindowSizeInPixels(window, &mut w, &mut h) };
        let mut px = vec![0u8; (w * h * 3) as usize];
        if let Some(read) = gl_symbol("glReadPixels") {
            let f: extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void) = unsafe { std::mem::transmute(read) };
            f(0, 0, w, h, 0x1907 /* GL_RGB */, 0x1401 /* GL_UNSIGNED_BYTE */, px.as_mut_ptr().cast());
            // GL rows run bottom-up; PPM rows top-down.
            let row = (w * 3) as usize;
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            for y in (0..h as usize).rev() {
                out.extend_from_slice(&px[y * row..(y + 1) * row]);
            }
            let path = std::env::var("STARLIGHT_DUMP_PATH").unwrap_or_else(|_| "starlight-frame.ppm".into());
            let _ = std::fs::write(&path, out);
            eprintln!("starlight-rt: wrote frame {n} ({w}x{h}) to {path}");
        }
    }
}
extern "C" fn ctx_update(_this: Id, _: Sel) {}
/// NSOpenGLContextParameterSwapInterval (222) is the one that matters.
extern "C" fn ctx_set_values(this: Id, _: Sel, values: *const i32, param: isize) {
    if param == 222 {
        let v = unsafe { *values };
        ctx(this).swap_interval = v;
        if CURRENT.with(|cur| cur.get()) == this {
            unsafe { sdl::SDL_GL_SetSwapInterval(swap_interval(v)) };
        }
    }
}
extern "C" fn ctx_get_values(this: Id, _: Sel, values: *mut i32, param: isize) {
    unsafe { *values = if param == 222 { ctx(this).swap_interval } else { 0 } };
}
extern "C" fn ctx_cgl(this: Id, _: Sel) -> Id {
    this
}
extern "C" fn ctx_pixel_format(_this: Id, _: Sel) -> Id {
    0
}

/// The SDL window was resized: EGL surfaces follow on their own, so nothing to do yet.
pub fn window_resized(_window: Id) {
    let _ = Rect::default();
}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    let object = class_named("NSObject");
    define_class("NSOpenGLPixelFormat", object, 8, m! { "initWithAttributes:" => pf_init, "getValues:forAttribute:forVirtualScreen:" => pf_get_values }, &[]);
    define_class(
        "NSOpenGLContext",
        object,
        8,
        m! {
            "initWithFormat:shareContext:" => ctx_init, "setView:" => ctx_set_view, "view" => ctx_view,
            "makeCurrentContext" => ctx_make_current, "flushBuffer" => ctx_flush, "update" => ctx_update,
            "setValues:forParameter:" => ctx_set_values, "getValues:forParameter:" => ctx_get_values,
            "CGLContextObj" => ctx_cgl, "pixelFormat" => ctx_pixel_format,
        },
        m! { "clearCurrentContext" => ctx_clear_current, "currentContext" => ctx_current },
    );
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    Vec::new()
}

#[cfg(test)]
mod glsl_tests {
    #[test]
    fn enables_gpu_shader5_below_400() {
        let fixed = super::lenient_glsl("#version 330\nuint x = 1;\n").unwrap();
        assert_eq!(fixed, "#version 330\n#extension GL_ARB_gpu_shader5 : enable\nuint x = 1;\n");
        assert!(super::lenient_glsl("#version 410 core\n").is_none());
        assert!(super::lenient_glsl("void main() {}").is_none());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pixel_format_attributes() {
        // DoubleBuffer, DepthSize 24, OpenGLProfile 4.1 core, Accelerated, 0.
        let attrs = [5u32, 12, 24, 99, 0x4100, 73, 0];
        let f = super::parse_attributes(attrs.as_ptr());
        assert!(f.double);
        assert_eq!((f.depth, f.profile), (24, 0x4100));
    }
}

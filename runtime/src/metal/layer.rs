//! CAMetalLayer and CAMetalDrawable on a Vulkan swapchain of the view's SDL window. nextDrawable acquires a
//! swapchain image (its texture is a borrowed StarlightMTLTexture). The first command buffer that renders into
//! it waits for the acquire. presentDrawable: on a command buffer moves the image to PRESENT_SRC in that buffer
//! and presents after its submission; a bare -[CAMetalDrawable present] (Roblox's way) does the same in a
//! small submission of its own, queued after everything committed before it.

use super::gpu::{self, Gpu, call, gpu};
use super::objects::{Texture, bag, make_view, new_of, texture};
use super::child::{self, Child};
use super::vk::*;
use crate::objc::*;
use super::pacer::{self, Line, Pacer};
use std::ffi::c_void;
use std::sync::Arc;

pub struct Layer {
    view: Id,
    sc: Option<Swapchain>,
    /// Studio: the layer's own surface in a window of widgets. The main thread moves it, whichever thread draws.
    child: std::sync::Mutex<Option<Child>>,
    /// It has shown a picture.
    shown: std::sync::atomic::AtomicBool,
}

struct Swapchain {
    surface: u64,
    swapchain: u64,
    format: u64,
    width: u32,
    height: u32,
    /// The size asked for (drawableSize or the view's); the surface may pick another extent.
    requested: (u32, u32),
    textures: Vec<Id>,
    /// Signalled by vkAcquireNextImageKHR (a small ring, one per acquire in flight).
    acquire: Vec<u64>,
    next_acquire: usize,
    /// Per image: signalled by the submission that renders it, waited on by present.
    rendered: Vec<u64>,
    /// Per image: still UNDEFINED/PRESENT since acquire (the first encoder moves it to GENERAL).
    fresh: Vec<bool>,
    /// Per image: the acquire semaphore no submission has waited on yet.
    waiting: Vec<Option<u64>>,
    /// Frame generation: `textures` are ours, and the pacer copies them into the swapchain's images.
    pacer: Option<Pacer>,
}

struct Drawable {
    layer: Id,
    index: u32,
    /// The pacer's line while Roblox holds its texture (gone once presented).
    line: Option<Arc<Line>>,
}

pub struct Present {
    pub acquired: Option<u64>,
    pub rendered: Option<u64>,
    swapchain: u64,
    index: u32,
    /// Shown by the pacer, after a made-up picture or not.
    paced: Option<(Arc<Line>, bool)>,
    /// STARLIGHT_DUMP_AT: the frame copied to a host buffer (written as PPM once the GPU is done); with frame
    /// generation also the made-up picture before it and the scene without the interface.
    pub dump: Vec<(super::objects::Buffer, u32, u32)>,
    /// Studio: the layer, and the size of the picture.
    child: Option<(Id, u32, u32)>,
}

/// STARLIGHT_DUMP_AT=S (with STARLIGHT_DUMP_PATH): dump the first frame presented S seconds after the first one. Not
/// `ready` (frame generation is on, but made no picture this time): 5 s more for a better one.
fn dump_due(ready: bool) -> bool {
    static AT: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    static START: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(at) = *AT.get_or_init(|| if cfg!(feature = "dev") { std::env::var("STARLIGHT_DUMP_AT").ok().and_then(|v| v.parse().ok()) } else { None }) else { return false };
    let now = crate::appkit::runloop::now();
    let start = *START.get_or_init(|| now);
    now - start >= at + if ready { 0.0 } else { 5.0 } && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// Under `renderdoccmd capture`, the dump also captures the next frame (RENDERDOC_API_1_1_0::TriggerCapture).
fn renderdoc_trigger() {
    let get = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"RENDERDOC_GetAPI".as_ptr()) };
    if get.is_null() {
        return;
    }
    let get: extern "C" fn(i32, *mut *const usize) -> i32 = unsafe { std::mem::transmute(get) };
    let mut api: *const usize = std::ptr::null();
    if get(10100, &mut api) == 1 && !api.is_null() {
        let trigger: extern "C" fn() = unsafe { std::mem::transmute(*api.add(15)) };
        trigger();
        eprintln!("starlight-rt: RenderDoc capture triggered");
    }
}

pub fn write_dump(b: &super::objects::Buffer, w: u32, h: u32, which: usize) {
    let px = unsafe { std::slice::from_raw_parts(b.ptr, (w * h * 4) as usize) }.to_vec(); // in one go: single bytes of GPU memory read slowly
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in px.chunks_exact(4) {
        out.extend_from_slice(&[p[2], p[1], p[0]]); // BGRA → RGB
    }
    let path = std::env::var("STARLIGHT_DUMP_PATH").unwrap_or_else(|_| "starlight-frame.ppm".into()) + ["", ".made.ppm", ".world.ppm"][which];
    let _ = std::fs::write(&path, out);
    eprintln!("starlight-rt: wrote Metal frame ({w}x{h}) to {path}");
}

unsafe extern "C" {
    fn SDL_Vulkan_CreateSurface(window: *mut c_void, instance: usize, alloc: *const c_void, surface: *mut u64) -> bool;
}

/// Layer state lives beside the object (its own state slot holds the property bag).
static LAYER_STATE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<usize, &'static mut Layer>>> =
    std::sync::LazyLock::new(Default::default);
fn layer(obj: Id) -> &'static mut Layer {
    let mut m = LAYER_STATE.lock().unwrap();
    let l = m.entry(obj).or_insert_with(|| Box::leak(Box::new(Layer { view: 0, sc: None, child: Default::default(), shown: Default::default() })));
    unsafe { &mut *(*l as *mut Layer) }
}

pub fn attach(obj: Id, view: Id) {
    layer(obj).view = view;
}
pub fn follow(obj: Id, view: Id) -> bool {
    let l = layer(obj);
    let mut child = l.child.lock().unwrap();
    if let Some(c) = child.as_mut() {
        c.follow(view);
        NAMED.lock().unwrap().push(obj);
    }
    child.is_some() && (!child::wayland() || l.shown.load(std::sync::atomic::Ordering::Acquire))
}
/// X11: what lies in front of a 3D view (`Child::uncover`).
pub fn uncover(obj: Id, covered: Vec<[i32; 4]>) {
    if let Some(c) = layer(obj).child.lock().unwrap().as_mut() {
        c.uncover(covered);
    }
}
/// The 3D views named since the last `painted`, back to front.
static NAMED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
/// Those of each window (by SDL's number) when they were last put in order.
static ORDER: std::sync::Mutex<Vec<(u32, Vec<usize>)>> = std::sync::Mutex::new(Vec::new());
/// A window of Studio's has been painted: what `follow` did not name is not on it now, and the rest lies as its views do.
pub fn painted(window: u32) {
    for obj in LAYERS.lock().unwrap().iter() {
        if let Some(c) = layer(*obj).child.lock().unwrap().as_mut().filter(|c| c.parent == window) {
            c.painted();
        }
    }
    let now = std::mem::take(&mut *NAMED.lock().unwrap());
    let mut order = ORDER.lock().unwrap();
    if order.iter().any(|o| o.0 == window && o.1 == now) {
        return;
    }
    for &obj in &now {
        if let Some(c) = layer(obj).child.lock().unwrap().as_ref().filter(|c| c.parent == window) {
            c.raise();
        }
    }
    order.retain(|o| o.0 != window);
    order.push((window, now));
}
/// A window of Studio's is about to go: its 3D views need new surfaces, once they are in a window again.
pub fn window_going(window: u32) {
    for obj in LAYERS.lock().unwrap().iter() {
        let l = layer(*obj);
        if let Some(c) = l.child.lock().unwrap().as_mut().filter(|c| c.parent == window) {
            c.orphan();
            l.shown.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}
/// Studio: takes the swapchain down with its surface, once the GPU is through with it.
fn drop_child(g: &Gpu, l: &mut Layer) {
    let child = l.child.lock().unwrap().take();
    l.shown.store(false, std::sync::atomic::Ordering::Release);
    if let Some(sc) = l.sc.take() {
        retire_swapchain(g, sc, true);
    }
    if let Some(c) = child {
        g.retire(move |_| c.destroy());
    }
}
extern "C" fn layer_dealloc(this: Id, _: Sel) {
    LAYERS.lock().unwrap().retain(|&l| l != this);
    if let Some(l) = LAYER_STATE.lock().unwrap().remove(&this) {
        let l = unsafe { Box::from_raw(l as *mut Layer) }; // leaked in `layer`
        let mut l = l;
        if l.sc.is_some() {
            drop_child(gpu(), &mut l);
        }
    }
    dispose(this);
}

fn semaphore(g: &Gpu) -> u64 {
    let ci = SemaphoreCreateInfo::default();
    let mut s = 0;
    call!(g.f, create_semaphore(g.device, &ci, gpu::null(), &mut s));
    s
}

/// MTLPixelFormat → swapchain VkFormat.
fn surface_format(pf: u64) -> u32 {
    match pf {
        81 => 50,  // BGRA8Unorm_sRGB
        115 => 97, // RGBA16Float
        94 => 58,  // BGR10A2Unorm
        _ => 44,   // BGRA8Unorm
    }
}

/// The user's choice (`STARLIGHT_VSYNC`: fifo, mailbox, immediate), else Roblox's `displaySyncEnabled`. A driver without the
/// chosen one of the two that never wait gets the other; FIFO (2) is the one every driver has.
fn present_mode(choice: Option<&str>, sync: bool, modes: &[u32]) -> u32 {
    let order: &[u32] = match choice {
        Some("fifo") => &[],
        Some("immediate") => &[0, 1],
        None if sync => &[],
        _ => &[1, 0],
    };
    order.iter().copied().find(|m| modes.contains(m)).unwrap_or(2)
}

fn create_swapchain(g: &Gpu, obj: Id, l: &mut Layer, mut old: Option<Swapchain>) -> Option<Swapchain> {
    if let Some(o) = &mut old && o.pacer.take().is_some() {
        pacer::free_drawn(&std::mem::take(&mut o.textures)); // its thread has let go of the swapchain
    }
    let (window, w, h) = crate::appkit::sdl_window_for_view(l.view);
    if window.is_null() {
        return None;
    }
    let b = bag(obj);
    let size_w = (b.f("drawableWidth") as u32).max(if b.vals.contains_key("drawableWidth") { 1 } else { w.max(1) });
    let size_h = (b.f("drawableHeight") as u32).max(if b.vals.contains_key("drawableHeight") { 1 } else { h.max(1) });
    let pf = b.u("pixelFormat");
    let surface = match &old {
        Some(o) => o.surface,
        None if crate::appkit::desktop() => {
            let (child, s) = Child::new(g, l.view)?;
            *l.child.lock().unwrap() = Some(child);
            ORDER.lock().unwrap().clear(); // it lies on top now
            s
        }
        None => {
            let mut s = 0;
            if !unsafe { SDL_Vulkan_CreateSurface(window.cast(), g.instance, std::ptr::null(), &mut s) } {
                eprintln!("starlight-rt: SDL_Vulkan_CreateSurface: {}", crate::appkit::sdl_error());
                return None;
            }
            let mut ok = 0;
            call!(g.f, get_physical_device_surface_support_khr(g.phys, g.family, s, &mut ok));
            if ok == 0 {
                eprintln!("starlight-rt: Metal: the queue cannot present to this window");
            }
            s
        }
    };
    if let Some(c) = l.child.lock().unwrap().as_ref() {
        c.fit(size_w, size_h);
    }
    let mut caps: SurfaceCapabilitiesKHR = unsafe { std::mem::zeroed() };
    call!(g.f, get_physical_device_surface_capabilities_khr(g.phys, surface, &mut caps));
    let extent = if caps.current_extent.width != u32::MAX { caps.current_extent } else { Extent2D { width: size_w, height: size_h } };
    let mut n = 0;
    call!(g.f, get_physical_device_surface_present_modes_khr(g.phys, surface, &mut n, std::ptr::null_mut()));
    let mut modes = vec![0u32; n as usize];
    call!(g.f, get_physical_device_surface_present_modes_khr(g.phys, surface, &mut n, modes.as_mut_ptr()));
    // Studio draws all its views on one thread. A floating panel's screen updates come at other times than the main window's, or not at
    // all while it is covered, and waiting for them held up everything (20 fps), so views there never wait.
    let sync = b.u("displaySyncEnabled") != 0 && !crate::appkit::in_panel(l.view);
    let mode = present_mode(std::env::var("STARLIGHT_VSYNC").ok().as_deref(), sync, &modes);
    let drawables = b.u("maximumDrawableCount").clamp(2, 3) as u32;
    let vkf = surface_format(pf);
    let paced = super::framegen::on() && vkf == 44; // the made-up pictures are written as BGRA8Unorm
    // The pacer has one picture on the screen, one waiting for its turn and one being copied.
    let count = (drawables + paced as u32).max(caps.min_image_count).min(if caps.max_image_count == 0 { 8 } else { caps.max_image_count });
    let ci = SwapchainCreateInfoKHR {
        surface,
        min_image_count: count,
        image_format: vkf,
        image_color_space: 0,
        image_extent: extent,
        image_array_layers: 1,
        image_usage: 0x10 | 0x1 | 0x2 | 0x4, // color attachment, transfer src/dst, sampled
        image_sharing_mode: 0,
        pre_transform: caps.current_transform,
        composite_alpha: 1,
        present_mode: mode,
        clipped: 1,
        old_swapchain: old.as_ref().map_or(0, |o| o.swapchain),
        ..Default::default()
    };
    let mut swapchain = 0;
    let r = call!(g.f, create_swapchain_khr(g.device, &ci, gpu::null(), &mut swapchain));
    if let Some(o) = old {
        retire_swapchain(g, o, false);
    }
    if r != 0 {
        eprintln!("starlight-rt: vkCreateSwapchainKHR failed ({})", r as i32);
        return None;
    }
    let mut ni = 0;
    call!(g.f, get_swapchain_images_khr(g.device, swapchain, &mut ni, std::ptr::null_mut()));
    let mut images = vec![0u64; ni as usize];
    call!(g.f, get_swapchain_images_khr(g.device, swapchain, &mut ni, images.as_mut_ptr()));
    super::vres::set_screen(extent.width, extent.height);
    let pf = if pf == 0 { 80 } else { pf };
    let textures: Vec<Id> = if paced { (0..drawables).map(|_| pacer::picture(pf, extent.width, extent.height)).collect() } else { images.iter().map(|&image| {
        let mut t = Texture { image, view: 0, mem: 0, format: pf, vk_format: vkf, ty: 2,
                              width: extent.width, height: extent.height, depth: 1, mips: 1, layers: 1, samples: 1, usage: 4,
                              aspect: 1, borrowed: true, host_copy: false, storage: 2, virt: None };
        t.view = make_view(g, &t, t.format, 2, (0, 1), (0, 1));
        let obj = new_of("StarlightMTLTexture");
        set_state(obj, t);
        obj
    }).collect() };
    let own = if paced { 0 } else { ni }; // the pacer has semaphores of its own
    let acquire = (0..own + (own > 0) as u32).map(|_| semaphore(g)).collect();
    let rendered = (0..own).map(|_| semaphore(g)).collect();
    eprintln!("starlight-rt: Metal swapchain {}x{} format {vkf} mode {mode} images {ni}{}", extent.width, extent.height, if paced { ", frame generation" } else { "" });
    let pacer = paced.then(|| {
        textures.iter().filter_map(|&t| texture(t)).for_each(|t| t.borrowed = true); // the window's, as far as the passes care
        Pacer::new(swapchain, images, &textures)
    });
    let ni = textures.len();
    Some(Swapchain { surface, swapchain, format: b.u("pixelFormat"), width: extent.width, height: extent.height, requested: (size_w, size_h), textures, acquire, next_acquire: 0,
                     rendered, fresh: vec![true; ni], waiting: vec![None; ni], pacer })
}

fn retire_swapchain(g: &Gpu, mut sc: Swapchain, surface_too: bool) {
    if sc.pacer.take().is_some() {
        pacer::free_drawn(&sc.textures);
    } else {
        sc.textures.iter().for_each(|&t| release(t));
    }
    let (swapchain, surface, sems): (u64, u64, Vec<u64>) = (sc.swapchain, sc.surface, sc.acquire.iter().chain(sc.rendered.iter()).copied().collect());
    g.retire(move |g| {
        g.idle();
        for s in sems {
            call!(g.f, destroy_semaphore(g.device, s, gpu::null()));
        }
        call!(g.f, destroy_swapchain_khr(g.device, swapchain, gpu::null()));
        if surface_too {
            call!(g.f, destroy_surface_khr(g.instance, surface, gpu::null()));
        }
    });
}

/// STARLIGHT_FPS=1 in Studio, which draws several views: each one's frames, and how long its thread waited for a picture to draw into
/// (0) and for the driver to take it (1), and how long after that the GPU was done (2).
fn tally(swapchain: u64, what: usize, size: (u32, u32), since: std::time::Instant) {
    struct View(u64, (u32, u32), u32, [f64; 3]);
    static VIEWS: std::sync::Mutex<(Option<std::time::Instant>, Vec<View>)> = std::sync::Mutex::new((None, Vec::new()));
    let ms = since.elapsed().as_secs_f64() * 1000.0;
    let mut all = VIEWS.lock().unwrap();
    let start = *all.0.get_or_insert_with(std::time::Instant::now);
    let i = all.1.iter().position(|v| v.0 == swapchain).unwrap_or_else(|| {
        all.1.push(View(swapchain, (0, 0), 0, [0.0; 3]));
        all.1.len() - 1
    });
    let v = &mut all.1[i];
    v.3[what] += ms;
    if what == 0 {
        (v.1, v.2) = (size, v.2 + 1);
    }
    let secs = start.elapsed().as_secs_f64();
    if secs >= 5.0 {
        for View(_, (w, h), n, [a, b, c]) in all.1.drain(..) {
            let each = n.max(1) as f64;
            eprintln!("starlight-rt: view {w}x{h}: {:.1} fps, waits {:.1} ms for a picture, {:.1} ms to hand it over, GPU done {:.1} ms later", n as f64 / secs, a / each, b / each, c / each);
        }
        all.0 = None;
    }
}
fn tallied() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::appkit::desktop() && std::env::var_os("STARLIGHT_FPS").is_some())
}

extern "C" fn next_drawable(this: Id, _: Sel) -> Id {
    let _t = super::objects::slow("nextDrawable");
    let g = gpu();
    let l = layer(this);
    let (window, vw, vh) = crate::appkit::sdl_window_for_view(l.view);
    let mut patience = u64::MAX;
    if crate::appkit::desktop() {
        // A view may be in no window for now, or move to another one (a panel that is torn off).
        if window.is_null() || vw == 0 || vh == 0 {
            return 0;
        }
        if l.child.lock().unwrap().as_ref().is_some_and(|c| c.parent != child::number(window)) {
            drop_child(g, l);
        }
        patience = 1_000_000_000; // as Metal: nobody may ever show the frames of a covered window
    }
    let b = bag(this);
    let want = if b.vals.contains_key("drawableWidth") { (b.f("drawableWidth") as u32, b.f("drawableHeight") as u32) } else { (vw, vh) };
    let stale = l.sc.as_ref().is_none_or(|s| s.requested != want || s.format != b.u("pixelFormat") || s.pacer.as_ref().map_or(super::framegen::on() && surface_format(s.format) == 44, |p| p.stale() || !super::framegen::on()));
    if stale {
        let old = l.sc.take();
        l.sc = create_swapchain(g, this, l, old);
    }
    for _attempt in 0..2 {
        let Some(sc) = l.sc.as_mut() else { return 0 };
        if let Some(p) = &sc.pacer {
            if let Some(i) = p.take() {
                sc.fresh[i] = true;
                let d = new_of("StarlightCAMetalDrawable");
                set_state(d, Drawable { layer: retain(this), index: i as u32, line: Some(p.line.clone()) });
                return autorelease(d);
            }
            if !p.stale() {
                return 0; // a hidden window: Metal gives no drawable after a second either
            }
            let old = l.sc.take();
            l.sc = create_swapchain(g, this, l, old);
            continue;
        }
        let sem = sc.acquire[sc.next_acquire];
        let mut index = 0;
        let since = std::time::Instant::now();
        let r = call!(g.f, acquire_next_image_khr(g.device, sc.swapchain, patience, sem, 0, &mut index));
        if tallied() {
            tally(sc.swapchain, 0, (sc.width, sc.height), since);
        }
        if r == 1 || r == 2 {
            return 0; // VK_NOT_READY, VK_TIMEOUT
        }
        if r == 0 || r == 1000001003 {
            // VK_SUCCESS / VK_SUBOPTIMAL_KHR
            sc.next_acquire = (sc.next_acquire + 1) % sc.acquire.len();
            sc.fresh[index as usize] = true;
            sc.waiting[index as usize] = Some(sem);
            let d = new_of("StarlightCAMetalDrawable");
            set_state(d, Drawable { layer: retain(this), index, line: None });
            return autorelease(d);
        }
        if super::objects::debug() {
            eprintln!("starlight-rt: vkAcquireNextImageKHR -> {}", r as i32);
        }
        // Out of date: rebuild and retry once.
        let old = l.sc.take();
        l.sc = create_swapchain(g, this, l, old);
    }
    0
}

impl Drop for Drawable {
    fn drop(&mut self) {
        if let Some(line) = &self.line {
            line.free(self.index as usize); // never presented
        }
        release(self.layer);
    }
}

/// Before the first encoder renders into a just-acquired swapchain image: UNDEFINED → GENERAL. Returns the
/// acquire semaphore the command buffer must wait on.
pub fn first_use(g: &Gpu, cmd: usize, tex: Id) -> Option<u64> {
    let t = texture(tex)?;
    if !t.borrowed {
        return None;
    }
    let image = t.image;
    // Find the swapchain owning it.
    for l in all_layers() {
        if let Some(sc) = layer(l).sc.as_mut() {
            if let Some(i) = sc.textures.iter().position(|&x| texture(x).is_some_and(|x| x.image == image)) {
                if sc.fresh[i] {
                    super::encode::image_barrier(g, cmd, image, 1, 0, 1);
                    sc.fresh[i] = false;
                    return sc.waiting[i].take();
                }
            }
        }
    }
    None
}

static LAYERS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
fn all_layers() -> Vec<Id> {
    LAYERS.lock().unwrap().clone()
}

/// At commit: GENERAL → PRESENT_SRC for a drawable the command buffer presents.
pub fn prepare_present(g: &Gpu, cmd: usize, drawable: Id) -> Option<Present> {
    let d = state::<Drawable>(drawable)?;
    let l = layer(d.layer);
    let sc = l.sc.as_mut()?;
    if d.line.as_ref().map(Arc::as_ptr) != sc.pacer.as_ref().map(|p| Arc::as_ptr(&p.line)) {
        return None; // from before the swapchain was made again
    }
    let t = texture(*sc.textures.get(d.index as usize)?)?;
    let image = t.image;
    let old = if sc.fresh[d.index as usize] { 0 } else { 1 };
    let made = sc.pacer.as_ref().filter(|_| old == 1).and_then(|p| super::framegen::make(g, cmd, t, texture(p.made[d.index as usize])?));
    let shown: Vec<&Texture> = [Some(&*t), made.as_ref().map(|m| m.0)].into_iter().flatten().filter(|_| old == 1).collect();
    gpu::marks::step(g, cmd, gpu::marks::GAME, || "effects of the whole frame, overlay".into());
    for p in &shown {
        super::effects::screen(g, cmd, p);
        super::overlay::draw(g, cmd, p.view, p.vk_format, sc.width, sc.height);
    }
    let mut dump = Vec::new();
    if old == 1 && dump_due(sc.pacer.is_none() || made.is_some()) {
        renderdoc_trigger();
        for p in shown.iter().copied().chain(made.as_ref().map(|m| m.1)) {
            let b = super::objects::make_buffer(g, sc.width as u64 * sc.height as u64 * 4, 0x2, true);
            super::encode::global_barrier(g, cmd);
            let region = BufferImageCopy {
                image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
                image_extent: Extent3D { width: sc.width, height: sc.height, depth: 1 },
                ..unsafe { std::mem::zeroed() }
            };
            call!(g.f, cmd_copy_image_to_buffer(cmd, p.image, 1, b.buf, 1, &region));
            dump.push((b, sc.width, sc.height));
        }
    }
    if let Some(line) = d.line.take() {
        super::encode::global_barrier(g, cmd);
        sc.fresh[d.index as usize] = false;
        return Some(Present { acquired: None, rendered: None, swapchain: 0, index: d.index, paced: Some((line, made.is_some())), dump, child: None });
    }
    super::encode::image_barrier(g, cmd, image, 1, old, 1000001002);
    sc.fresh[d.index as usize] = false;
    Some(Present { acquired: sc.waiting[d.index as usize].take(), rendered: Some(sc.rendered[d.index as usize]), swapchain: sc.swapchain, index: d.index, paced: None, dump, child: crate::appkit::desktop().then_some((d.layer, sc.width, sc.height)) })
}

/// The first picture is on its way: from now on the window leaves a hole for it.
fn child_shown(obj: Id) {
    let l = layer(obj);
    if !l.shown.swap(true, std::sync::atomic::Ordering::AcqRel) {
        let view = l.view;
        crate::appkit::runloop::run_on_main(move || crate::appkit::desk::soil_view(view));
    }
}
/// Frames presented so far (jitter sequence, debugging).
pub static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn present(g: &Gpu, mut p: Present, value: u64) {
    crate::appkit::gl::fps_tick(FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
    for (i, (b, w, h)) in p.dump.drain(..).enumerate() {
        g.after(value, Box::new(move || write_dump(&b, w, h, i)));
    }
    if let Some((line, made)) = p.paced {
        line.push(p.index as usize, value, made);
        return;
    }
    let pi = PresentInfoKHR {
        wait_semaphore_count: 1,
        p_wait_semaphores: p.rendered.as_slice().as_ptr(),
        swapchain_count: 1,
        p_swapchains: &p.swapchain,
        p_image_indices: &p.index,
        ..Default::default()
    };
    // Held until the driver has handed the picture over: the main thread changes the same surface when the view moves.
    let mut child = p.child.map(|(l, wide, high)| (layer(l).child.lock().unwrap(), wide, high));
    if let Some((c, wide, high)) = &mut child
        && let Some(c) = c.as_mut()
    {
        c.dress(*wide, *high);
    }
    let since = std::time::Instant::now();
    let r = g.with_queue(|q| call!(g.f, queue_present_khr(q, &pi)));
    if tallied() {
        tally(p.swapchain, 1, (0, 0), since);
        let (swapchain, handed) = (p.swapchain, std::time::Instant::now());
        g.after(value, Box::new(move || tally(swapchain, 2, (0, 0), handed)));
    }
    drop(child);
    if let Some((l, ..)) = p.child {
        child_shown(l);
    }
    if r != 0 && r != 1000001003 && r != (-1000001004i32) as u32 {
        eprintln!("starlight-rt: vkQueuePresentKHR failed ({})", r as i32);
    }
}

extern "C" fn drawable_texture(this: Id, _: Sel) -> Id {
    let Some(d) = state::<Drawable>(this) else { return 0 };
    layer(d.layer).sc.as_ref().and_then(|sc| sc.textures.get(d.index as usize).copied()).unwrap_or(0)
}
extern "C" fn drawable_layer(this: Id, _: Sel) -> Id {
    state::<Drawable>(this).map_or(0, |d| d.layer)
}
extern "C" fn drawable_present(this: Id, _: Sel) {
    super::encode::present_now(this);
}
extern "C" fn drawable_id(this: Id, _: Sel) -> u64 {
    state::<Drawable>(this).map_or(0, |d| d.index as u64)
}
extern "C" fn drawable_presented_time(_: Id, _: Sel) -> f64 {
    0.0
}
extern "C" fn nothing(_: Id, _: Sel) -> Id {
    0
}
extern "C" fn ignore1(_: Id, _: Sel, _: Id) {}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CgSize {
    w: f64,
    h: f64,
}
extern "C" fn set_drawable_size(this: Id, _: Sel, s: CgSize) {
    if super::objects::debug() {
        eprintln!("starlight-rt: Metal setDrawableSize {}x{}", s.w, s.h);
    }
    // Apple's logs "ignoring invalid setDrawableSize" and keeps the old one. (Studio sends 0x0 when a web page covers its Toolbox.)
    if !(s.w >= 1.0 && s.h >= 1.0) {
        return;
    }
    super::vres::set_screen(s.w as u32, s.h as u32);
    let b = bag(this);
    b.vals.insert("drawableWidth".into(), s.w.to_bits());
    b.vals.insert("drawableHeight".into(), s.h.to_bits());
}
extern "C" fn drawable_size(this: Id, _: Sel) -> CgSize {
    let b = bag(this);
    if b.vals.contains_key("drawableWidth") {
        return CgSize { w: b.f("drawableWidth"), h: b.f("drawableHeight") };
    }
    let (_, w, h) = crate::appkit::sdl_window_for_view(layer(this).view);
    if super::objects::debug() {
        eprintln!("starlight-rt: Metal drawableSize (view) {w}x{h}");
    }
    CgSize { w: w as f64, h: h as f64 }
}
extern "C" fn layer_init(this: Id, _: Sel) -> Id {
    LAYERS.lock().unwrap().push(this);
    let b = bag(this);
    b.vals.insert("pixelFormat".into(), 80);
    b.vals.insert("displaySyncEnabled".into(), 1);
    b.vals.insert("maximumDrawableCount".into(), 3);
    b.vals.insert("framebufferOnly".into(), 1);
    b.vals.insert("contentsScale".into(), 1.0f64.to_bits());
    this
}
extern "C" fn layer_new(cls: Id, _: Sel) -> Id {
    autorelease(layer_init(create_instance(cls as *mut Class), 0))
}

pub fn register_classes(object: Option<*mut Class>) {
    macro_rules! m { ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] }; }
    let ca = class_named("CALayer").or(object);
    let cls = define_class("CAMetalLayer", ca, 8, m! {
        "init" => layer_init, "dealloc" => layer_dealloc, "contents" => nothing, "setContents:" => ignore1, "nextDrawable" => next_drawable, "setDrawableSize:" => set_drawable_size, "drawableSize" => drawable_size,
    }, m! { "layer" => layer_new, "new" => layer_new });
    // Plain properties live in the layer's bag.
    let props: &[(&str, bool)] = &[("pixelFormat", false), ("framebufferOnly", true), ("maximumDrawableCount", false),
        ("displaySyncEnabled", true), ("presentsWithTransaction", true), ("allowsNextDrawableTimeout", true),
        ("wantsExtendedDynamicRangeContent", true), ("opaque", true)];
    let mut list: Vec<(String, usize)> = Vec::new();
    for &(p, boolean) in props {
        let setter = format!("set{}{}:", p[..1].to_uppercase(), &p[1..]);
        list.push((p.into(), super::objects::bag_getter(boolean)));
        list.push((setter, super::objects::bag_setter(boolean)));
    }
    list.push(("contentsScale".into(), super::objects::bag_getter_f()));
    list.push(("setContentsScale:".into(), super::objects::bag_setter_f()));
    list.push(("device".into(), super::device_imp as *const () as usize));
    for n in ["setDevice:", "setColorspace:", "setFrame:", "setBackgroundColor:", "setNeedsDisplay", "removeFromSuperlayer",
              "setDelegate:", "setEdrMetadata:", "setHidden:"] {
        list.push((n.into(), ignore1 as *const () as usize));
    }
    add_methods(cls, list.iter().map(|(n, f)| (crate::objc::sel(n), *f)));
    define_class("StarlightCAMetalDrawable", object, 8, m! {
        "texture" => drawable_texture, "layer" => drawable_layer, "present" => drawable_present, "drawableID" => drawable_id,
        "presentedTime" => drawable_presented_time, "addPresentedHandler:" => ignore1,
    }, &[]);
}

// ---------------------------------------------------------------------------------------------
// CADisplayLink (-[NSView displayLinkWithTarget:selector:], macOS 14): calls [target selector:link] on the main
// run loop once per display refresh. Timestamps use CACurrentMediaTime's clock (CLOCK_MONOTONIC).

struct DisplayLink {
    target: Id,
    selector: Sel,
    paused: bool,
    timer: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Seconds between the timer's calls.
    every: f64,
    timestamp: f64,
    target_timestamp: f64,
    range: FrameRateRange,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameRateRange {
    minimum: f32,
    maximum: f32,
    preferred: f32,
}
pub extern "C" fn ca_frame_rate_range_make(minimum: f32, maximum: f32, preferred: f32) -> FrameRateRange {
    FrameRateRange { minimum, maximum, preferred }
}

fn link(obj: Id) -> Option<&'static mut DisplayLink> {
    state::<DisplayLink>(obj)
}
fn period(l: &DisplayLink) -> f64 {
    let hz = crate::appkit::refresh_rate();
    let want = if l.range.preferred > 0.0 { l.range.preferred as f64 } else if l.range.maximum > 0.0 { l.range.maximum as f64 } else { hz };
    1.0 / want.clamp(1.0, hz.max(1.0))
}
extern "C" fn link_tick(obj: usize, _: usize) {
    let Some(l) = link(obj) else { return };
    if l.paused {
        return;
    }
    if l.every != period(l) {
        restart(obj); // frame generation went on or off, or the window changed screens
    }
    let now = crate::appkit::runloop::now();
    if super::objects::debug() && l.timestamp > 0.0 && now - l.timestamp > 3.0 * period(l) {
        eprintln!("starlight-rt: Metal: display link gap {:.1} ms", (now - l.timestamp) * 1e3);
    }
    l.timestamp = now;
    l.target_timestamp = now + period(l);
    let (target, selector) = (l.target, l.selector);
    msg1(target, selector, obj);
}
pub extern "C" fn view_display_link(_view: Id, _: Sel, target: Id, selector: Sel) -> Id {
    let obj = new_of("CADisplayLink");
    set_state(obj, DisplayLink { target, selector, paused: false, timer: None, every: 0.0, timestamp: 0.0, target_timestamp: 0.0, range: FrameRateRange::default() });
    autorelease(obj)
}
fn restart(obj: Id) {
    let Some(l) = link(obj) else { return };
    if let Some(t) = l.timer.take() {
        t.store(false, std::sync::atomic::Ordering::Release);
    }
    let p = period(l);
    l.every = p;
    retain(obj);
    l.timer = Some(crate::appkit::runloop::add_timer(p, p, true, crate::appkit::runloop::Action::Callback(link_tick, obj), 0));
}
extern "C" fn link_add(this: Id, _: Sel, _rl: Id, _mode: Id) {
    restart(this);
}
extern "C" fn link_invalidate(this: Id, _: Sel) {
    if let Some(t) = link(this).and_then(|l| l.timer.take()) {
        t.store(false, std::sync::atomic::Ordering::Release);
    }
}
extern "C" fn link_set_paused(this: Id, _: Sel, p: bool) {
    if let Some(l) = link(this) {
        l.paused = p;
    }
}
extern "C" fn link_paused(this: Id, _: Sel) -> bool {
    link(this).is_some_and(|l| l.paused)
}
extern "C" fn link_timestamp(this: Id, _: Sel) -> f64 {
    link(this).map_or(0.0, |l| l.timestamp)
}
extern "C" fn link_target_timestamp(this: Id, _: Sel) -> f64 {
    link(this).map_or(0.0, |l| l.target_timestamp)
}
extern "C" fn link_duration(this: Id, _: Sel) -> f64 {
    link(this).map_or(0.0, |l| period(l))
}
extern "C" fn link_range(this: Id, _: Sel) -> FrameRateRange {
    link(this).map_or(FrameRateRange::default(), |l| l.range)
}
extern "C" fn link_set_range(this: Id, _: Sel, r: FrameRateRange) {
    if let Some(l) = link(this) {
        l.range = r;
        if l.timer.is_some() {
            restart(this);
        }
    }
}
extern "C" fn link_set_fps(this: Id, _: Sel, fps: isize) {
    link_set_range(this, 0, FrameRateRange { minimum: 0.0, maximum: fps as f32, preferred: fps as f32 });
}

pub fn register_display_link(object: Option<*mut Class>) {
    macro_rules! m { ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] }; }
    define_class("CADisplayLink", object, 8, m! {
        "addToRunLoop:forMode:" => link_add, "removeFromRunLoop:forMode:" => link_invalidate, "invalidate" => link_invalidate,
        "setPaused:" => link_set_paused, "isPaused" => link_paused, "timestamp" => link_timestamp,
        "targetTimestamp" => link_target_timestamp, "duration" => link_duration, "preferredFrameRateRange" => link_range,
        "setPreferredFrameRateRange:" => link_set_range, "setPreferredFramesPerSecond:" => link_set_fps,
    }, &[]);
    if let Some(view) = class_named("NSView") {
        add_methods(view, [(crate::objc::sel("displayLinkWithTarget:selector:"), view_display_link as *const () as usize)]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn present_mode() {
        use super::present_mode as mode;
        let all = [0, 1, 2, 3];
        assert_eq!([Some("fifo"), Some("mailbox"), Some("immediate"), None].map(|c| mode(c, true, &all)), [2, 1, 0, 2]);
        assert_eq!(mode(None, false, &all), 1);
        assert_eq!((mode(Some("mailbox"), true, &[0, 2]), mode(Some("immediate"), true, &[1, 2]), mode(Some("immediate"), true, &[2])), (0, 1, 2), "fallbacks");
    }
}

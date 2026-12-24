//! Command queues, command buffers and the render / compute / blit encoders. Encoders record straight into
//! the command buffer's VkCommandBuffer. Metal tracks hazards itself; we put one global memory barrier at
//! every encoder boundary (ponytail: coarse; narrow to per-resource barriers if profiling shows it matters).

use super::format;
use super::gpu::{self, Gpu, call, gpu};
use super::objects::{self, Buffer, DepthStencil, Region, Sampler, Texture, bag, buffer, new_of, texture};
use super::pipeline::{ComputePipeline, RenderPipeline};
use super::vk::*;
use crate::objc::foundation::{block_copy, block_invoke, block_release};
use crate::objc::*;
use std::sync::Mutex;

// ---------------------------------------------------------------------------------------------
// Command pools: one per command buffer, recycled after completion.

static POOLS: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

pub fn take_pool(g: &Gpu) -> (u64, usize) {
    if let Some(p) = POOLS.lock().unwrap().pop() {
        return p;
    }
    let ci = CommandPoolCreateInfo { flags: 1, queue_family_index: g.family, ..Default::default() }; // transient
    let mut pool = 0;
    gpu::check("vkCreateCommandPool", call!(g.f, create_command_pool(g.device, &ci, gpu::null(), &mut pool))).unwrap();
    let ai = CommandBufferAllocateInfo { command_pool: pool, level: 0, command_buffer_count: 1, ..Default::default() };
    let mut cmd = 0;
    gpu::check("vkAllocateCommandBuffers", call!(g.f, allocate_command_buffers(g.device, &ai, &mut cmd))).unwrap();
    (pool, cmd)
}
pub fn give_pool(g: &Gpu, p: (u64, usize)) {
    call!(g.f, reset_command_pool(g.device, p.0, 0));
    POOLS.lock().unwrap().push(p);
}
pub fn begin(g: &Gpu, cmd: usize) {
    let bi = CommandBufferBeginInfo { flags: 1, ..Default::default() }; // one time submit
    call!(g.f, begin_command_buffer(cmd, &bi));
}

/// Records `f`, submits it and waits.
pub fn immediate(g: &Gpu, f: impl FnOnce(usize)) {
    let p = take_pool(g);
    begin(g, p.1);
    f(p.1);
    call!(g.f, end_command_buffer(p.1));
    let v = g.submit(&[p.1], &[], &[]);
    g.wait(v);
    give_pool(g, p);
}
/// `immediate` without the wait (textures without host image copy): what is submitted later runs after it.
fn queued(g: &Gpu, f: impl FnOnce(usize)) {
    let p = take_pool(g);
    begin(g, p.1);
    f(p.1);
    call!(g.f, end_command_buffer(p.1));
    let v = g.submit(&[p.1], &[], &[]);
    g.after(v, Box::new(move || give_pool(gpu(), p)));
}

pub fn global_barrier(g: &Gpu, cmd: usize) {
    let mb = MemoryBarrier2 {
        src_stage_mask: gpu::STAGE_ALL_COMMANDS,
        src_access_mask: gpu::ACCESS_MEMORY_WRITE,
        dst_stage_mask: gpu::STAGE_ALL_COMMANDS,
        dst_access_mask: gpu::ACCESS_MEMORY_READ | gpu::ACCESS_MEMORY_WRITE,
        ..Default::default()
    };
    let di = DependencyInfo { memory_barrier_count: 1, p_memory_barriers: &mb, ..Default::default() };
    call!(g.f, cmd_pipeline_barrier2(cmd, &di));
}

pub fn image_barrier(g: &Gpu, cmd: usize, image: u64, aspect: u32, old: u32, new: u32) {
    let b = ImageMemoryBarrier2 {
        src_stage_mask: gpu::STAGE_ALL_COMMANDS,
        src_access_mask: gpu::ACCESS_MEMORY_WRITE,
        dst_stage_mask: gpu::STAGE_ALL_COMMANDS,
        dst_access_mask: gpu::ACCESS_MEMORY_READ | gpu::ACCESS_MEMORY_WRITE,
        old_layout: old,
        new_layout: new,
        src_queue_family_index: !0,
        dst_queue_family_index: !0,
        image,
        subresource_range: ImageSubresourceRange { aspect_mask: aspect, base_mip_level: 0, level_count: !0, base_array_layer: 0, layer_count: !0 },
        ..Default::default()
    };
    let di = DependencyInfo { image_memory_barrier_count: 1, p_image_memory_barriers: &b, ..Default::default() };
    call!(g.f, cmd_pipeline_barrier2(cmd, &di));
}

const GENERAL: u32 = 1;

/// New images go UNDEFINED → GENERAL once (on the host when host image copy is available).
pub fn initial_layout(g: &Gpu, t: &Texture, host: bool) {
    let aspect = if t.aspect == 6 { 6 } else { t.aspect };
    if host {
        let ti = HostImageLayoutTransitionInfo {
            image: t.image,
            old_layout: 0,
            new_layout: GENERAL,
            subresource_range: ImageSubresourceRange { aspect_mask: aspect, base_mip_level: 0, level_count: !0, base_array_layer: 0, layer_count: !0 },
            ..Default::default()
        };
        gpu::check("vkTransitionImageLayoutEXT", call!(g.f, transition_image_layout_ext(g.device, 1, &ti))).unwrap();
    } else {
        queued(g, |cmd| image_barrier(g, cmd, t.image, aspect, 0, GENERAL));
    }
}

fn copy_region(t: &Texture, r: Region, level: u32, slice: u32, bpr: u64, bpi: u64) -> (u32, u32, ImageSubresourceLayers, Offset3D, Extent3D) {
    let (_, block_bytes, block_w) = format::pixel(t.format).unwrap_or((0, 4, 1));
    let row_texels = if bpr == 0 { 0 } else { (bpr / block_bytes as u64) as u32 * block_w };
    let image_rows = if bpi == 0 || bpr == 0 { 0 } else { (bpi / bpr) as u32 * block_w };
    let three_d = t.ty == 7;
    let aspect = if t.aspect == 6 { 2 } else { t.aspect };
    let sub = ImageSubresourceLayers { aspect_mask: aspect, mip_level: level, base_array_layer: if three_d { 0 } else { slice }, layer_count: 1 };
    let (mut x, mut y, mut w, mut h) = (r.x as u32, r.y as u32, r.w as u32, r.h as u32);
    if let Some((vw, vh)) = t.virt {
        // A texture `vres` made smaller: Roblox's region scaled to it (a readback gets the smaller image, top left).
        let (sx, sy) = (t.width as f32 / vw as f32, t.height as f32 / vh as f32);
        let f = |v: u32, s: f32| (v as f32 * s).round() as u32;
        let (lw, lh) = ((t.width >> level).max(1), (t.height >> level).max(1));
        (x, y) = (f(x, sx).min(lw), f(y, sy).min(lh));
        (w, h) = (f(w, sx).clamp(1, lw - x.min(lw - 1)), f(h, sy).clamp(1, lh - y.min(lh - 1)));
    }
    let off = Offset3D { x: x as i32, y: y as i32, z: r.z as i32 };
    let ext = Extent3D { width: w, height: h, depth: r.d.max(1) as u32 };
    (row_texels, image_rows, sub, off, ext)
}

/// replaceRegion: synchronous CPU write into the texture.
pub fn upload(g: &Gpu, t: &Texture, r: Region, level: u32, slice: u32, bytes: *const u8, bpr: u64, bpi: u64) {
    let (row, rows, sub, off, ext) = copy_region(t, r, level, slice, bpr, bpi);
    if t.host_copy {
        let region = MemoryToImageCopy { p_host_pointer: bytes.cast(), memory_row_length: row, memory_image_height: rows,
                                         image_subresource: sub, image_offset: off, image_extent: ext, ..Default::default() };
        let ci = CopyMemoryToImageInfo { dst_image: t.image, dst_image_layout: GENERAL, region_count: 1, p_regions: &region, ..Default::default() };
        let res = call!(g.f, copy_memory_to_image_ext(g.device, &ci));
        if res != 0 {
            eprintln!("starlight-rt: Metal: vkCopyMemoryToImageEXT failed ({})", res as i32);
        }
        return;
    }
    // Staging buffer: the whole region's bytes.
    let rows_total = if rows > 0 { (bpi * ext.depth as u64) as usize } else { (bpr as usize) * (r.h as usize).div_ceil(format::pixel(t.format).map_or(1, |p| p.2 as usize)) };
    let staging = objects::make_buffer(g, rows_total as u64, 0x1, true);
    unsafe { std::ptr::copy_nonoverlapping(bytes, staging.ptr, rows_total) };
    let region = BufferImageCopy { buffer_offset: 0, buffer_row_length: row, buffer_image_height: rows, image_subresource: sub, image_offset: off, image_extent: ext };
    queued(g, |cmd| {
        image_barrier(g, cmd, t.image, t.aspect, GENERAL, GENERAL);
        call!(g.f, cmd_copy_buffer_to_image(cmd, staging.buf, t.image, GENERAL, 1, &region));
        image_barrier(g, cmd, t.image, t.aspect, GENERAL, GENERAL);
    });
}

// ---------------------------------------------------------------------------------------------
// Queues and command buffers

pub struct CmdBuf {
    pub pool: (u64, usize),
    pub cmd: usize,
    pub completed: Vec<Id>,
    pub scheduled: Vec<Id>,
    pub presents: Vec<Id>,
    /// Acquire semaphores of the drawables it renders into.
    pub waits: Vec<u64>,
    /// Descriptor pools for layouts too big for push descriptors (reset and reused after completion).
    pub desc_pools: Vec<u64>,
    pub status: u64,
    pub value: u64,
    /// Transient resources (setBytes copies, attachment views) freed after completion.
    pub transient: Vec<Box<dyn FnOnce(&Gpu) + Send>>,
    pub queue: Id,
    /// Ring for `vres`'s patched constant blocks: (VkBuffer, mapping, bytes used); returned to `RINGS` after completion.
    ring: Option<(u64, usize, u64)>,
    /// `vres` patches per (buffer, offset, slot): Some(copy) or None (not a block to patch). Roblox's buffers sit in
    /// GPU memory the CPU reads uncached, so each is looked at once per command buffer.
    vcache: std::collections::HashMap<(Id, u64, usize, bool, bool), Option<BufBind>>,
}

/// Host-visible rings of `RING` bytes, reused across command buffers.
static RINGS: Mutex<Vec<objects::Buffer>> = Mutex::new(Vec::new());
const RING: u64 = 1 << 20;
unsafe impl Send for CmdBuf {}

pub extern "C" fn dev_new_queue(_: Id, _: Sel) -> Id {
    gpu();
    new_of("StarlightMTLCommandQueue")
}
extern "C" fn queue_command_buffer(this: Id, _: Sel) -> Id {
    let g = gpu();
    let pool = take_pool(g);
    begin(g, pool.1);
    let obj = new_of("StarlightMTLCommandBuffer");
    g.open_command_buffer(obj);
    set_state(obj, CmdBuf { pool, cmd: pool.1, completed: Vec::new(), scheduled: Vec::new(), presents: Vec::new(), waits: Vec::new(), desc_pools: Vec::new(), status: 1, value: 0,
                            transient: Vec::new(), queue: this, ring: None, vcache: Default::default() });
    autorelease(obj)
}
pub fn cb(obj: Id) -> &'static mut CmdBuf {
    state::<CmdBuf>(obj).expect("MTLCommandBuffer state")
}

extern "C" fn cb_add_completed(this: Id, _: Sel, block: Id) {
    cb(this).completed.push(block_copy(block));
}
extern "C" fn cb_add_scheduled(this: Id, _: Sel, block: Id) {
    cb(this).scheduled.push(block_copy(block));
}
extern "C" fn cb_present(this: Id, _: Sel, drawable: Id) {
    cb(this).presents.push(retain(drawable));
}
extern "C" fn cb_present_after(this: Id, s: Sel, drawable: Id, _t: f64) {
    cb_present(this, s, drawable);
}

fn call_handlers(obj: Id, blocks: &[Id]) {
    for &b in blocks {
        let f: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(block_invoke(b)) };
        f(b, obj);
        block_release(b);
    }
}

extern "C" fn cb_commit(this: Id, _: Sel) {
    let _t = super::objects::slow("commit");
    let g = gpu();
    let c = cb(this);
    if c.status >= 2 {
        return;
    }
    let mut waits: Vec<_> = c.waits.drain(..).map(|s| (s, gpu::STAGE_ALL_COMMANDS)).collect();
    let mut signals = Vec::new();
    let mut presents = Vec::new();
    for &d in &c.presents {
        if let Some(p) = super::layer::prepare_present(g, c.cmd, d) {
            waits.extend(p.acquired.map(|s| (s, gpu::STAGE_ALL_COMMANDS)));
            signals.extend(p.rendered);
            presents.push(p);
        }
    }
    gpu::marks::step(g, c.cmd, gpu::marks::GAME, || "the end of a command buffer".into());
    call!(g.f, end_command_buffer(c.cmd));
    c.status = 2;
    retain(this);
    c.value = g.submit(&[c.cmd], &waits, &signals);
    for p in presents {
        super::layer::present(g, p, c.value);
    }
    c.status = 3;
    let scheduled = std::mem::take(&mut c.scheduled);
    call_handlers(this, &scheduled);
    let value = c.value;
    let obj = this;
    g.after(value, Box::new(move || {
        let g = gpu();
        let c = cb(obj);
        c.status = 4;
        for f in c.transient.drain(..) {
            f(g);
        }
        give_pool(g, c.pool);
        for p in c.desc_pools.drain(..) {
            call!(g.f, reset_descriptor_pool(g.device, p, 0));
            FREE_DESC_POOLS.lock().unwrap().push(p);
        }
        g.close_command_buffer(obj);
        let completed = std::mem::take(&mut c.completed);
        call_handlers(obj, &completed);
        for d in c.presents.drain(..) {
            release(d);
        }
        release(obj);
    }));
}
/// -[CAMetalDrawable present]: the layout change and present in a submission of their own. Queue order puts it
/// after the command buffers already committed, which is when Metal presents too.
pub fn present_now(drawable: Id) {
    let _t = super::objects::slow("present");
    let g = gpu();
    let p = take_pool(g);
    begin(g, p.1);
    g.open_command_buffer(p.1); // what is released meanwhile may be in it (the overlay draws twice with frame generation)
    let Some(pr) = super::layer::prepare_present(g, p.1, drawable) else {
        call!(g.f, end_command_buffer(p.1));
        g.close_command_buffer(p.1);
        give_pool(g, p);
        return;
    };
    call!(g.f, end_command_buffer(p.1));
    let waits: Vec<_> = pr.acquired.map(|s| (s, gpu::STAGE_ALL_COMMANDS)).into_iter().collect();
    let value = g.submit(&[p.1], &waits, pr.rendered.as_slice());
    super::layer::present(g, pr, value);
    g.after(value, Box::new(move || {
        gpu().close_command_buffer(p.1);
        give_pool(gpu(), p);
    }));
}

extern "C" fn cb_wait(this: Id, _: Sel) {
    let _t = super::objects::slow("waitUntilCompleted");
    let c = cb(this);
    if c.status >= 2 {
        gpu().wait(c.value);
        // The completion thread may not have run the handlers yet; Metal guarantees status only.
        while cb(this).status < 4 {
            std::thread::yield_now();
        }
    }
}
extern "C" fn cb_status(this: Id, _: Sel) -> u64 {
    cb(this).status
}
extern "C" fn cb_zero(_: Id, _: Sel) -> u64 {
    0
}
extern "C" fn cb_time(_: Id, _: Sel) -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}
extern "C" fn cb_ignore1(_: Id, _: Sel, _: Id) {}
extern "C" fn cb_ignore0(_: Id, _: Sel) {}
extern "C" fn cb_queue(this: Id, _: Sel) -> Id {
    cb(this).queue
}

// ---------------------------------------------------------------------------------------------
// Encoders

#[derive(Clone, Copy, Default, PartialEq)]
pub struct BufBind {
    pub buf: u64,
    pub offset: u64,
    /// From `offset` to the buffer's end.
    pub size: u64,
    /// The buffer's mapping (0: not mapped).
    ptr: usize,
}

#[derive(Default)]
struct Bindings {
    bufs: [[BufBind; 31]; 2],
    views: [[u64; 32]; 2],
    samplers: [[u64; 16]; 2],
    dirty: bool,
    /// flush's descriptor lists, kept to avoid allocating per draw.
    buf_infos: Vec<DescriptorBufferInfo>,
    img_infos: Vec<DescriptorImageInfo>,
    writes: Vec<WriteDescriptorSet>,
    /// Last topology and index buffer (buffer, offset, type) recorded, to skip repeats.
    topology: u32,
    index: (u64, u64, u32),
}

pub struct Encoder {
    cmdbuf: Id,
    cmd: usize,
    kind: u8, // b'r', b'c', b'b'
    b: Box<Bindings>,
    render_pipeline: Id,
    compute_pipeline: Id,
    vertex_dirty: bool,
    queries: u64,
    query_count: u32,
    visibility: Id,
    pending_queries: Vec<(u32, u64)>,
    query_open: bool,
    width: u32,
    height: u32,
    /// Drawable pass: (Roblox's scene view, our upscaled view) to swap when sampled (`upscale`).
    upscale: Option<(u64, u64)>,
    drawable: bool,
    /// The drawable pass's first sampled texture was looked at (only it can be the scene, see `set_texture`).
    scene_checked: bool,
    /// Debug: the first textures sampled in a drawable pass (size, usage, format), logged when the list changes.
    bound: Vec<(u32, u32, u64, u64)>,
    /// A 3D geometry pass: jittered viewport, camera read from `Globals` (`temporal`).
    jitter: bool,
    /// Into (render) or reading (compute) targets `vres` made smaller: real / Roblox's size.
    vscale: Option<(f32, f32)>,
    /// Buffers bound as copies at slots 0 and 1 per stage (for offset-only rebinds).
    vsrc: [[Id; 2]; 2],
    /// Not a geometry pass (post effect, depth-only) or compute: slot 1 may hold a post-effect block.
    post: bool,
    /// Such a render pass while the player changes Roblox's bloom (`effects::bloom`); in the drawable pass only until its
    /// first draw, because the interface follows.
    bloom: bool,
    /// State that `motion` repeats with a draw.
    viewport: vk::Viewport,
    scissor: Rect2D,
    cull: u32,
    front: u32,
    depth_write: bool,
    /// Draws of the scene's geometry whose objects may move; `record` is on in the passes that count, `solid` until the
    /// motion vectors of the solid ones are built.
    record: bool,
    solid: bool,
    draws: Vec<super::motion::Draw>,
    /// Drawable pass with frame generation: where to stop for a copy of the scene (`cut`).
    cut: Option<Cut>,
}

/// What it takes to go on with a drawable pass after its first draw: its attachments, and the drawable's texture.
struct Cut {
    colors: Vec<RenderingAttachmentInfo>,
    depth: RenderingAttachmentInfo,
    stencil: RenderingAttachmentInfo,
    target: Id,
}

/// Frame generation needs the frame without the interface, exactly as it ends up on the screen: Roblox's own colour grading
/// happens in the draw that puts the scene into the drawable. So the pass stops after that draw, for a copy.
fn cut(g: &Gpu, e: &mut Encoder) {
    let Some(mut c) = e.cut.take_if(|_| e.upscale.is_some_and(|(_, ours)| e.b.views[1][0] == ours)) else { return };
    let Some(target) = texture(c.target) else { return };
    call!(g.f, cmd_end_rendering(e.cmd));
    super::framegen::keep_world(g, e.cmd, target);
    gpu::marks::step(g, e.cmd, gpu::marks::GAME, || "Roblox's final pass, after the scene".into());
    c.colors.iter_mut().chain([&mut c.depth, &mut c.stencil]).for_each(|a| a.load_op = 0); // what is there stays
    let ri = RenderingInfo {
        render_area: Rect2D { offset: Offset2D { x: 0, y: 0 }, extent: Extent2D { width: e.width, height: e.height } },
        layer_count: 1,
        color_attachment_count: c.colors.len() as u32,
        p_color_attachments: c.colors.as_ptr(),
        p_depth_attachment: if c.depth.image_view != 0 { &c.depth } else { gpu::null() },
        p_stencil_attachment: if c.stencil.image_view != 0 { &c.stencil } else { gpu::null() },
        ..Default::default()
    };
    call!(g.f, cmd_begin_rendering(e.cmd, &ri)); // pipeline, bindings and dynamic state outlive the break
}

fn enc(obj: Id) -> &'static mut Encoder {
    state::<Encoder>(obj).expect("encoder state")
}

fn new_encoder(cmdbuf: Id, kind: u8, class: &str) -> (Id, &'static mut Encoder) {
    let g = gpu();
    let c = cb(cmdbuf);
    global_barrier(g, c.cmd);
    if kind != b'r' {
        gpu::marks::step(g, c.cmd, gpu::marks::GAME, || format!("Roblox's {} encoder", if kind == b'c' { "compute" } else { "copy" }));
    }
    let obj = new_of(class);
    let b = Box::new(Bindings { topology: u32::MAX, ..Default::default() });
    set_state(obj, Encoder { cmdbuf, cmd: c.cmd, kind, b, render_pipeline: 0, compute_pipeline: 0, vertex_dirty: false,
                             queries: 0, query_count: 0, visibility: 0, pending_queries: Vec::new(), query_open: false, width: 0, height: 0,
                             upscale: None, drawable: false, scene_checked: false, bound: Vec::new(), jitter: false, vscale: None, vsrc: [[0; 2]; 2], post: kind == b'c', bloom: false,
                             viewport: Default::default(), scissor: Default::default(), cull: 0, front: front_face(0), depth_write: false, record: false, solid: false, draws: Vec::new(), cut: None });
    (autorelease(obj), enc(obj))
}

fn attachment_view(g: &Gpu, c: &mut CmdBuf, tex: Id, level: u64, slice: u64) -> Option<(u64, &'static Texture)> {
    let t = texture(tex)?;
    if level == 0 && slice == 0 && t.mips == 1 && t.layers == 1 && t.ty != 7 {
        return Some((t.view, t));
    }
    // A single-level, single-layer view for rendering.
    let ty = if t.ty == 4 { 4 } else { 2 };
    let view = objects::make_view(g, t, t.format, ty, (level as u32, 1), (slice as u32, 1));
    c.transient.push(Box::new(move |g| call!(g.f, destroy_image_view(g.device, view, gpu::null()))));
    Some((view, t))
}

/// Metal's DontCare load/store actions keep the contents on the Intel/AMD Macs we report (immediate-mode GPUs), and
/// Roblox relies on it: it resolves its MSAA scene with storeAction MultisampleResolve and later loads the MSAA
/// target again. So DontCare loads and every store keep the data (STORE costs nothing extra on desktop GPUs).
fn load_op(a: u64) -> u32 {
    if a == 2 { 1 } else { 0 } // Clear, else Load
}
const STORE: u32 = 0;

extern "C" fn cb_render_encoder(this: Id, _: Sel, desc: Id) -> Id {
    let g = gpu();
    let (obj, e) = new_encoder(this, b'r', "StarlightMTLRenderCommandEncoder");
    let c = cb(this);
    let ca = objects::o(desc, "colorAttachments");
    let n = if ca != 0 { bag(ca).items.len() } else { 0 };
    let mut colors = Vec::new();
    let (mut w, mut h) = (u32::MAX, u32::MAX);
    for i in 0..n {
        let a = objects::item(ca, i);
        let ab = bag(a);
        let mut info = RenderingAttachmentInfo { image_layout: GENERAL, ..Default::default() };
        if let Some((view, t)) = attachment_view(g, c, ab.o("texture"), ab.u("level"), ab.u("slice")) {
            if let Some(s) = super::layer::first_use(g, c.cmd, ab.o("texture")) {
                c.waits.push(s);
            }
            let l = ab.u("level") as u32;
            w = w.min((t.width >> l).max(1));
            h = h.min((t.height >> l).max(1));
            info.image_view = view;
            info.load_op = load_op(ab.u("loadAction"));
            let store = ab.u("storeAction");
            info.store_op = STORE;
            if store == 2 || store == 3 {
                if let Some((rv, _)) = attachment_view(g, c, ab.o("resolveTexture"), ab.u("resolveLevel"), ab.u("resolveSlice")) {
                    // AVERAGE for float/normalized formats; integer formats only allow SAMPLE_ZERO (Metal's too).
                    info.resolve_mode = if format::is_integer(t.format) { 1 } else { 2 };
                    info.resolve_image_view = rv;
                    info.resolve_image_layout = GENERAL;
                }
            }
            info.clear_value.color.float32 = [ab.f("clearR") as f32, ab.f("clearG") as f32, ab.f("clearB") as f32, ab.f("clearA") as f32];
        }
        colors.push(info);
    }
    while colors.last().is_some_and(|c| c.image_view == 0) {
        colors.pop();
    }
    let mut ds_info = |key: &str, depth: bool| -> RenderingAttachmentInfo {
        let a = objects::o(desc, key);
        let mut info = RenderingAttachmentInfo { image_layout: GENERAL, ..Default::default() };
        if a == 0 {
            return info;
        }
        let ab = bag(a);
        if let Some((view, t)) = attachment_view(g, cb(this), ab.o("texture"), ab.u("level"), ab.u("slice")) {
            if depth != format::is_depth(t.format) && !(format::has_stencil(t.format) && !depth) {
                return info;
            }
            info.image_view = view;
            info.load_op = load_op(ab.u("loadAction"));
            info.store_op = STORE;
            info.clear_value.depth_stencil = ClearDepthStencilValue { depth: ab.f("clearDepth") as f32, stencil: ab.u("clearStencil") as u32 };
            let l = ab.u("level") as u32;
            w = w.min((t.width >> l).max(1));
            h = h.min((t.height >> l).max(1));
        }
        info
    };
    let depth = ds_info("depthAttachment", true);
    let stencil = ds_info("stencilAttachment", false);
    if w == u32::MAX {
        w = bag(desc).u("renderTargetWidth").max(1) as u32;
        h = bag(desc).u("renderTargetHeight").max(1) as u32;
    }
    e.width = w;
    e.height = h;
    let first = (0..n).map(|i| bag(objects::item(ca, i)).o("texture")).find(|&t| t != 0)
        .or_else(|| { let a = objects::o(desc, "depthAttachment"); (a != 0).then(|| bag(a).o("texture")) });
    // Not a geometry pass (colour and depth): post effects, and depth-only passes such as the depth resolve.
    e.post = colors.is_empty() || depth.image_view == 0;
    e.bloom = e.post && !colors.is_empty() && super::effects::bloom().is_some();
    e.vscale = first.and_then(texture).and_then(|t| t.virt.map(|v| (t.width as f32 / v.0 as f32, t.height as f32 / v.1 as f32)));

    // Occlusion queries (visibility result buffer): reset outside rendering.
    let vis = bag(desc).o("visibilityResultBuffer");
    if vis != 0 {
        let qci = QueryPoolCreateInfo { query_type: 0, query_count: 1024, ..Default::default() };
        let mut pool = 0;
        call!(g.f, create_query_pool(g.device, &qci, gpu::null(), &mut pool));
        call!(g.f, cmd_reset_query_pool(e.cmd, pool, 0, 1024));
        e.queries = pool;
        e.visibility = vis;
        cb(this).transient.push(Box::new(move |g| call!(g.f, destroy_query_pool(g.device, pool, gpu::null()))));
    }

    let ri = RenderingInfo {
        render_area: Rect2D { offset: Offset2D { x: 0, y: 0 }, extent: Extent2D { width: w, height: h } },
        layer_count: 1,
        color_attachment_count: colors.len() as u32,
        p_color_attachments: colors.as_ptr(),
        p_depth_attachment: if depth.image_view != 0 { &depth } else { gpu::null() },
        p_stencil_attachment: if stencil.image_view != 0 { &stencil } else { gpu::null() },
        ..Default::default()
    };
    let color0 = if n > 0 { bag(objects::item(ca, 0)).o("texture") } else { 0 };
    e.drawable = texture(color0).is_some_and(|t| t.borrowed);
    e.upscale = super::upscale::before_pass(g, e.cmd, color0, w, h);
    let depth_tex = { let a = objects::o(desc, "depthAttachment"); if a != 0 { bag(a).o("texture") } else { 0 } };
    e.jitter = super::temporal::pass(g, e.cmd, super::upscale::scene_size(), w, h, !colors.is_empty(), depth_tex);
    e.record = e.jitter && super::motion::wanted();
    e.solid = e.record && super::temporal::motion_pending();
    gpu::marks::step(g, e.cmd, gpu::marks::GAME, || format!("Roblox's {} pass {w}x{h}, {} colours, depth {}", if e.drawable { "final" } else { "render" }, colors.len(), depth.image_view != 0));
    call!(g.f, cmd_begin_rendering(e.cmd, &ri));
    if e.upscale.is_some() && super::framegen::on() {
        e.cut = Some(Cut { colors, depth, stencil, target: color0 });
    }
    // Metal's defaults for per-encoder state.
    set_viewport_rect(e, Viewport { x: 0.0, y: 0.0, w: w as f64, h: h as f64, znear: 0.0, zfar: 1.0 });
    let sc = Rect2D { offset: Offset2D { x: 0, y: 0 }, extent: Extent2D { width: w, height: h } };
    e.scissor = sc;
    call!(g.f, cmd_set_scissor(e.cmd, 0, 1, &sc));
    call!(g.f, cmd_set_cull_mode(e.cmd, 0));
    call!(g.f, cmd_set_front_face(e.cmd, front_face(0)));
    apply_depth_stencil(g, e.cmd, &DepthStencil { depth_compare: 7, ..Default::default() });
    call!(g.f, cmd_set_stencil_reference(e.cmd, 3, 0));
    call!(g.f, cmd_set_depth_bias_enable(e.cmd, 0));
    call!(g.f, cmd_set_depth_bias(e.cmd, 0.0, 0.0, 0.0));
    if g.eds3 {
        call!(g.f, cmd_set_depth_clamp_enable_ext(e.cmd, 0));
        call!(g.f, cmd_set_polygon_mode_ext(e.cmd, 0));
    }
    obj
}

/// MTLWinding (Clockwise 0, CounterClockwise 1) → VkFrontFace, accounting for the y-flipped viewport.
fn front_face(winding: u64) -> u32 {
    static FLIP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let flip = *FLIP.get_or_init(|| std::env::var("STARLIGHT_METAL_FLIP_WINDING").is_ok_and(|v| v == "1"));
    let cw = (winding == 0) ^ flip;
    cw as u32 // VK_FRONT_FACE_COUNTER_CLOCKWISE 0, CLOCKWISE 1
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Viewport {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    znear: f64,
    zfar: f64,
}
/// Metal's NDC has y up, Vulkan's y down: a negative-height viewport flips it back.
fn set_viewport_rect(e: &mut Encoder, mut v: Viewport) {
    if e.jitter {
        let (jx, jy) = super::temporal::jitter();
        v.x += jx as f64;
        v.y += jy as f64;
    }
    let vp = vk::Viewport { x: v.x as f32, y: (v.y + v.h) as f32, width: v.w as f32, height: -v.h as f32, min_depth: v.znear as f32, max_depth: v.zfar as f32 };
    e.viewport = vp;
    call!(gpu().f, cmd_set_viewport(e.cmd, 0, 1, &vp));
}
use super::vk;

fn apply_depth_stencil(g: &Gpu, cmd: usize, s: &DepthStencil) {
    let test = s.depth_compare != 7 || s.depth_write;
    call!(g.f, cmd_set_depth_test_enable(cmd, test as u32));
    call!(g.f, cmd_set_depth_write_enable(cmd, s.depth_write as u32));
    call!(g.f, cmd_set_depth_compare_op(cmd, s.depth_compare));
    call!(g.f, cmd_set_stencil_test_enable(cmd, s.stencil as u32));
    for (face, f) in [(1u32, &s.front), (2u32, &s.back)] {
        call!(g.f, cmd_set_stencil_op(cmd, face, f.fail, f.pass, f.depth_fail, f.compare));
        call!(g.f, cmd_set_stencil_compare_mask(cmd, face, f.read_mask));
        call!(g.f, cmd_set_stencil_write_mask(cmd, face, f.write_mask));
    }
}

extern "C" fn re_set_pipeline(this: Id, _: Sel, p: Id) {
    let e = enc(this);
    e.render_pipeline = p;
    if let Some(rp) = state::<RenderPipeline>(p) {
        call!(gpu().f, cmd_bind_pipeline(e.cmd, 0, rp.pipeline));
    }
    e.b.dirty = true;
    e.vertex_dirty = true;
}
fn set_buffer(this: Id, stage: usize, buf: Id, offset: u64, index: u64) {
    let e = enc(this);
    if e.jitter && stage == 0 && index == 0 && let Some(b) = buffer(buf) && !b.ptr.is_null() && offset + 64 <= b.size {
        super::temporal::camera(unsafe { b.ptr.add(offset as usize) }.cast());
    }
    let Some(i) = (index as usize).checked_sub(0).filter(|&i| i < 31) else { return };
    let mut new = buffer(buf).map_or(BufBind::default(), |b| BufBind { buf: b.buf, offset, size: b.size - offset.min(b.size), ptr: b.ptr as usize });
    if i < 2 {
        let scaled = (i == 0 || e.post) && scaled_globals(e);
        let bloom = i == 1 && stage == 1 && e.bloom;
        e.vsrc[stage][i] = if scaled || bloom { buf } else { 0 };
        if (scaled || bloom) && let Some(c) = patched_copy(e, buf, offset, i, scaled, bloom) {
            new = c;
        }
    }
    if e.b.bufs[stage][i] != new {
        e.b.bufs[stage][i] = new;
        e.b.dirty = true;
        if stage == 0 {
            e.vertex_dirty = true;
        }
    }
}
/// Passes into `vres` targets, and every compute pass while `vres` is on (their textures may be bound later).
fn scaled_globals(e: &Encoder) -> bool {
    e.vscale.is_some() && e.kind == b'r' || e.kind == b'c' && super::vres::scale() < 1.0
}
/// A scaled pass binds Roblox's `Globals` (slot 0, `CB0`) and post-effect constants (slot 1, `CB1`) as copies with
/// the sizes of the smaller targets (`vres`), from a ring of ours. So does a post effect when the player changes the bloom.
fn patched_copy(e: &mut Encoder, buf: Id, offset: u64, slot: usize, scaled: bool, bloom: bool) -> Option<BufBind> {
    let c = cb(e.cmdbuf);
    let key = (buf, offset, slot, scaled, bloom);
    if let Some(hit) = c.vcache.get(&key) {
        return *hit;
    }
    let made = patch_new(c, buf, offset, slot, scaled, bloom);
    c.vcache.insert(key, made);
    made
}
/// Copies out of host-visible VRAM (write-combined: plain loads are uncached) with streaming loads.
unsafe fn read_uncached(src: *const u8, dst: *mut u8, len: usize) {
    #[cfg(target_arch = "x86_64")]
    if (src as usize).is_multiple_of(16) && std::is_x86_feature_detected!("sse4.1") {
        unsafe { stream_copy(src, dst, len) };
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
}
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn stream_copy(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::{__m128i, _mm_storeu_si128, _mm_stream_load_si128};
    for i in (0..len).step_by(16) {
        unsafe { _mm_storeu_si128(dst.add(i).cast::<__m128i>(), _mm_stream_load_si128(src.add(i).cast::<__m128i>().cast_mut())) };
    }
}
fn patch_new(c: &mut CmdBuf, buf: Id, offset: u64, slot: usize, scaled: bool, bloom: bool) -> Option<BufBind> {
    let b = buffer(buf)?;
    let len = if slot == 0 { 992 } else { 288 };
    if b.ptr.is_null() || offset + len > b.size {
        return None;
    }
    let src = unsafe { b.ptr.add(offset as usize) };
    let mut block = [0f32; 248];
    if slot == 0 {
        let inv = super::vres::globals(src)?;
        unsafe { read_uncached(src, block.as_mut_ptr().cast(), 992) };
        (block[200], block[201]) = (inv[0], inv[1]);
    } else {
        let first = unsafe { std::ptr::read_unaligned(src.cast::<[f32; 4]>()) };
        let scaled = scaled && super::vres::is_post(first);
        let bloom = super::effects::bloom().filter(|_| bloom && super::vres::is_texture_size(first));
        if !scaled && bloom.is_none() {
            return None;
        }
        unsafe { read_uncached(src, block.as_mut_ptr().cast(), 288) };
        if scaled {
            super::vres::patch_post(&mut block[..72]);
        }
        if let Some(by) = bloom {
            super::effects::patch_bloom(&mut block[..72], by);
        }
    }
    if c.ring.is_none_or(|r| r.2 + len > RING) {
        let ring = RINGS.lock().unwrap().pop().unwrap_or_else(|| objects::make_buffer(gpu(), RING, 0x10 | 0x20, true));
        c.ring = Some((ring.buf, ring.ptr as usize, 0));
        c.transient.push(Box::new(move |_| RINGS.lock().unwrap().push(ring)));
    }
    let (ring, ptr, used) = c.ring.unwrap();
    unsafe { std::ptr::copy_nonoverlapping(block.as_ptr().cast::<u8>(), (ptr as *mut u8).add(used as usize), len as usize) };
    c.ring = Some((ring, ptr, used + len.next_multiple_of(256)));
    Some(BufBind { buf: ring, offset: used, size: len, ptr })
}
fn set_offset(this: Id, stage: usize, offset: u64, index: u64) {
    let e = enc(this);
    if index < 2 && e.vsrc[stage][index as usize] != 0 {
        let buf = e.vsrc[stage][index as usize];
        return set_buffer(this, stage, buf, offset, index);
    }
    if let Some(bb) = e.b.bufs[stage].get_mut(index as usize).filter(|bb| bb.offset != offset) {
        let total = bb.offset + bb.size;
        bb.offset = offset;
        bb.size = total.saturating_sub(offset);
        e.b.dirty = true;
        if stage == 0 {
            e.vertex_dirty = true;
        }
    }
}
extern "C" fn re_vertex_buffer(this: Id, _: Sel, buf: Id, offset: u64, index: u64) {
    set_buffer(this, 0, buf, offset, index);
}
extern "C" fn re_fragment_buffer(this: Id, _: Sel, buf: Id, offset: u64, index: u64) {
    set_buffer(this, 1, buf, offset, index);
}
extern "C" fn re_vertex_offset(this: Id, _: Sel, offset: u64, index: u64) {
    set_offset(this, 0, offset, index);
}
extern "C" fn re_fragment_offset(this: Id, _: Sel, offset: u64, index: u64) {
    set_offset(this, 1, offset, index);
}
fn set_texture(this: Id, stage: usize, tex: Id, index: u64) {
    let e = enc(this);
    if e.kind == b'c' && let Some(t) = texture(tex) && let Some(v) = t.virt {
        e.vscale = Some((t.width as f32 / v.0 as f32, t.height as f32 / v.1 as f32));
    }
    // Roblox's final pass draws the scene composite first, then the UI, whose textures can match the scene's size
    // (full-screen CanvasGroups render to textures at the scene's resolution): only the first one is a candidate.
    if stage == 1 && index == 0 && e.drawable && objects::debug() && e.bound.len() < 6 && let Some(t) = texture(tex) {
        let k = (t.width, t.height, t.usage, t.format);
        if e.bound.last() != Some(&k) {
            e.bound.push(k);
        }
    }
    if stage == 1 && index == 0 && e.drawable && !e.scene_checked && texture(tex).is_some() {
        e.scene_checked = true;
        super::upscale::seen(tex, e.width, e.height);
    }
    if let Some(v) = e.b.views[stage].get_mut(index as usize) {
        let mut new = texture(tex).map_or(0, |t| t.view);
        if let Some((scene, ours)) = e.upscale && new == scene {
            new = ours;
        }
        if *v != new {
            *v = new;
            e.b.dirty = true;
        }
    }
}
fn set_sampler(this: Id, stage: usize, s: Id, index: u64) {
    let e = enc(this);
    if let Some(v) = e.b.samplers[stage].get_mut(index as usize) {
        let new = state::<Sampler>(s).map_or(0, |s| s.0);
        if *v != new {
            *v = new;
            e.b.dirty = true;
        }
    }
}
extern "C" fn re_vertex_texture(this: Id, _: Sel, t: Id, i: u64) {
    set_texture(this, 0, t, i);
}
extern "C" fn re_fragment_texture(this: Id, _: Sel, t: Id, i: u64) {
    set_texture(this, 1, t, i);
}
extern "C" fn re_vertex_sampler(this: Id, _: Sel, s: Id, i: u64) {
    set_sampler(this, 0, s, i);
}
extern "C" fn re_fragment_sampler(this: Id, _: Sel, s: Id, i: u64) {
    set_sampler(this, 1, s, i);
}
extern "C" fn re_depth_stencil(this: Id, _: Sel, s: Id) {
    let e = enc(this);
    let ds = state::<DepthStencil>(s).copied().unwrap_or(DepthStencil { depth_compare: 7, ..Default::default() });
    e.depth_write = ds.depth_write;
    apply_depth_stencil(gpu(), e.cmd, &ds);
}
extern "C" fn re_stencil_ref(this: Id, _: Sel, v: u32) {
    call!(gpu().f, cmd_set_stencil_reference(enc(this).cmd, 3, v));
}
extern "C" fn re_cull(this: Id, _: Sel, m: u64) {
    let e = enc(this);
    e.cull = m as u32;
    call!(gpu().f, cmd_set_cull_mode(e.cmd, e.cull));
}
extern "C" fn re_winding(this: Id, _: Sel, w: u64) {
    let e = enc(this);
    e.front = front_face(w);
    call!(gpu().f, cmd_set_front_face(e.cmd, e.front));
}
extern "C" fn re_fill(this: Id, _: Sel, m: u64) {
    let g = gpu();
    if g.eds3 {
        call!(g.f, cmd_set_polygon_mode_ext(enc(this).cmd, m as u32)); // Fill 0, Lines 1
    }
}
extern "C" fn re_depth_bias(this: Id, _: Sel, bias: f32, slope: f32, clamp: f32) {
    let g = gpu();
    let cmd = enc(this).cmd;
    call!(g.f, cmd_set_depth_bias_enable(cmd, (bias != 0.0 || slope != 0.0) as u32));
    call!(g.f, cmd_set_depth_bias(cmd, bias, clamp, slope));
}
extern "C" fn re_depth_clip(this: Id, _: Sel, mode: u64) {
    let g = gpu();
    if g.eds3 {
        call!(g.f, cmd_set_depth_clamp_enable_ext(enc(this).cmd, (mode == 1) as u32)); // Clip 0, Clamp 1
    }
}
extern "C" fn re_viewport(this: Id, _: Sel, mut v: Viewport) {
    let e = enc(this);
    if let Some((sx, sy)) = e.vscale {
        (v.x, v.w, v.y, v.h) = (v.x * sx as f64, v.w * sx as f64, v.y * sy as f64, v.h * sy as f64);
    }
    set_viewport_rect(e, v);
}
#[repr(C)]
pub struct Scissor {
    x: u64,
    y: u64,
    w: u64,
    h: u64,
}
extern "C" fn re_scissor(this: Id, _: Sel, s: Scissor) {
    let e = enc(this);
    let (mut x, mut y, mut w, mut h) = (s.x as u32, s.y as u32, s.w as u32, s.h as u32);
    if let Some((sx, sy)) = e.vscale {
        let f = |v: u32, s: f32| (v as f32 * s).round() as u32;
        (x, y, w, h) = (f(x, sx).min(e.width), f(y, sy).min(e.height), f(w, sx), f(h, sy));
        (w, h) = (w.min(e.width - x), h.min(e.height - y));
    }
    let r = Rect2D { offset: Offset2D { x: x as i32, y: y as i32 }, extent: Extent2D { width: w, height: h } };
    e.scissor = r;
    call!(gpu().f, cmd_set_scissor(e.cmd, 0, 1, &r));
}
extern "C" fn re_visibility(this: Id, _: Sel, mode: u64, offset: u64) {
    let g = gpu();
    let e = enc(this);
    if e.queries == 0 {
        return;
    }
    if e.query_open {
        call!(g.f, cmd_end_query(e.cmd, e.queries, e.query_count - 1));
        e.query_open = false;
    }
    if mode != 0 && e.query_count < 1024 {
        call!(g.f, cmd_begin_query(e.cmd, e.queries, e.query_count, (mode == 2) as u32)); // Counting: precise
        e.pending_queries.push((e.query_count, offset));
        e.query_count += 1;
        e.query_open = true;
    }
}

/// Pushes descriptors and binds vertex buffers for the current pipeline when anything changed.
fn flush(g: &Gpu, e: &mut Encoder) {
    e.bloom &= !e.drawable;
    let (layout, bindings, bind_point, push, set_layout) = if e.kind == b'r' {
        let Some(p) = state::<RenderPipeline>(e.render_pipeline) else { return };
        if e.vertex_dirty {
            for &vb in &p.vertex_buffers {
                let bb = e.b.bufs[0][vb as usize];
                if bb.buf != 0 {
                    call!(g.f, cmd_bind_vertex_buffers(e.cmd, vb, 1, &bb.buf, &bb.offset));
                }
            }
            e.vertex_dirty = false;
        }
        (p.layout.layout, &p.layout.bindings, 0, p.layout.push, p.layout.set_layout)
    } else {
        let Some(p) = state::<ComputePipeline>(e.compute_pipeline) else { return };
        (p.layout.layout, &p.layout.bindings, 1, p.layout.push, p.layout.set_layout)
    };
    if !e.b.dirty || bindings.is_empty() {
        return;
    }
    let set = if push { 0 } else { descriptor_set(g, cb(e.cmdbuf), set_layout) };
    let b = &mut *e.b;
    let (bufs, imgs, w) = (&mut b.buf_infos, &mut b.img_infos, &mut b.writes);
    bufs.clear();
    imgs.clear();
    w.clear();
    // Reserved up front: the writes point into these lists, which must not reallocate below.
    bufs.reserve(bindings.len());
    imgs.reserve(bindings.len());
    for &(binding, ty) in bindings {
        let stage = if binding >= 96 { 1 } else { 0 };
        let slot = (binding % 96) as usize;
        match ty {
            6 | 7 => {
                let bb = b.bufs[stage][slot.min(30)];
                if bb.buf == 0 {
                    continue;
                }
                bufs.push(DescriptorBufferInfo { buffer: bb.buf, offset: bb.offset, range: if ty == 6 { bb.size.min(65536) } else { bb.size } });
            }
            2 | 3 => {
                let v = b.views[stage][(slot - 32).min(31)];
                if v == 0 {
                    continue;
                }
                imgs.push(DescriptorImageInfo { image_view: v, image_layout: GENERAL, ..Default::default() });
            }
            0 => {
                let s = b.samplers[stage][(slot - 64).min(15)];
                if s == 0 {
                    continue;
                }
                imgs.push(DescriptorImageInfo { sampler: s, ..Default::default() });
            }
            _ => continue,
        }
        let is_buf = matches!(ty, 6 | 7);
        w.push(WriteDescriptorSet {
            dst_set: set,
            dst_binding: binding,
            descriptor_count: 1,
            descriptor_type: ty,
            p_buffer_info: if is_buf { bufs.last().unwrap() } else { gpu::null() },
            p_image_info: if is_buf { gpu::null() } else { imgs.last().unwrap() },
            ..Default::default()
        });
    }
    if !push {
        call!(g.f, update_descriptor_sets(g.device, w.len() as u32, w.as_ptr(), 0, gpu::null()));
        call!(g.f, cmd_bind_descriptor_sets(e.cmd, bind_point, layout, 0, 1, &set, 0, gpu::null()));
    } else if !w.is_empty() {
        call!(g.f, cmd_push_descriptor_set_khr(e.cmd, bind_point, layout, 0, w.len() as u32, w.as_ptr()));
    }
    b.dirty = false;
}

static FREE_DESC_POOLS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// A descriptor set for a layout above the push limit, from the command buffer's current pool (a new one when full).
fn descriptor_set(g: &Gpu, c: &mut CmdBuf, set_layout: u64) -> u64 {
    for _ in 0..2 {
        if let Some(&pool) = c.desc_pools.last() {
            let ai = DescriptorSetAllocateInfo { descriptor_pool: pool, descriptor_set_count: 1, p_set_layouts: &set_layout, ..Default::default() };
            let mut set = 0;
            if call!(g.f, allocate_descriptor_sets(g.device, &ai, &mut set)) == 0 {
                return set;
            }
        }
        let pool = FREE_DESC_POOLS.lock().unwrap().pop().unwrap_or_else(|| {
            // 64 sets of up to 31 buffers + 32 textures + 16 samplers per stage, two stages.
            let sizes = [(6, 64 * 62), (7, 64 * 62), (2, 64 * 64), (3, 64 * 16), (0, 64 * 32)]
                .map(|(ty, n)| DescriptorPoolSize { ty, descriptor_count: n });
            let ci = DescriptorPoolCreateInfo { max_sets: 64, pool_size_count: sizes.len() as u32, p_pool_sizes: sizes.as_ptr(), ..Default::default() };
            let mut p = 0;
            gpu::check("vkCreateDescriptorPool", call!(g.f, create_descriptor_pool(g.device, &ci, gpu::null(), &mut p))).unwrap();
            p
        });
        c.desc_pools.push(pool);
    }
    panic!("starlight-rt: vkAllocateDescriptorSets fails on a fresh pool");
}

fn set_topology(g: &Gpu, e: &mut Encoder, prim: u32) {
    if e.b.topology != prim {
        e.b.topology = prim;
        call!(g.f, cmd_set_primitive_topology(e.cmd, prim));
    }
}
extern "C" fn re_draw(this: Id, _: Sel, prim: u64, start: u64, count: u64, instances: u64) {
    re_draw_base(this, 0, prim, start, count, instances, 0);
}
extern "C" fn re_draw_base(this: Id, _: Sel, prim: u64, start: u64, count: u64, instances: u64, base_instance: u64) {
    let g = gpu();
    let e = enc(this);
    flush(g, e);
    set_topology(g, e, prim as u32);
    call!(g.f, cmd_draw(e.cmd, count as u32, instances.max(1) as u32, start as u32, base_instance as u32));
    if e.cut.is_some() {
        cut(g, e);
    }
    if e.record {
        record(e, prim, None, [count as u32, instances.max(1) as u32, start as u32, 0, base_instance as u32]);
    }
}
/// Keeps a draw of the scene's geometry for its objects' motion vectors (`motion`).
fn record(e: &mut Encoder, topology: u64, index: Option<(u64, u64, u32)>, args: [u32; 5]) {
    let Some(p) = state::<RenderPipeline>(e.render_pipeline) else { return };
    let solid = e.solid && e.depth_write;
    let Some(motion) = (if solid { &p.motion } else { &p.see_through }).as_ref().filter(|_| p.vertex_buffers.len() <= 4) else { return };
    let bufs = &e.b.bufs[0];
    let mut vertex = [(0, 0, 0); 4];
    for (v, &b) in vertex.iter_mut().zip(&p.vertex_buffers) {
        *v = (b, bufs[b as usize].buf, bufs[b as usize].offset);
    }
    let instance = p.instance.map_or(0, |(binding, offset, stride)| {
        let b = bufs[binding as usize];
        let at = offset as u64 + args[4] as u64 * stride as u64;
        if b.ptr == 0 || at + 4 > b.size { 0 } else { unsafe { ((b.ptr as u64 + b.offset + at) as *const u32).read_unaligned() } }
    });
    let fragment = if solid { &[][..] } else { motion.get().and_then(Option::as_ref).map_or(&[][..], |p| &p.fragment) };
    let fragment = fragment.iter().map(|&(binding, ty)| {
        use super::motion::Resource;
        let slot = binding as usize % 96;
        match ty {
            6 | 7 => Resource::Buffer(e.b.bufs[1][slot.min(30)]),
            0 => Resource::Sampler(e.b.samplers[1][(slot - 64).min(15)]),
            _ => Resource::Image(e.b.views[1][(slot - 32).min(31)]),
        }
    }).collect();
    e.draws.push(super::motion::Draw {
        fragment,
        pipeline: motion.clone(), bufs: super::motion::SLOTS.map(|s| bufs[s]), vertex, index, args, topology: topology as u32,
        viewport: e.viewport, scissor: e.scissor, cull: e.cull, front: e.front, instance,
    });
}
extern "C" fn re_draw_indexed(this: Id, s: Sel, prim: u64, count: u64, ty: u64, ib: Id, ib_off: u64, instances: u64) {
    re_draw_indexed_base(this, s, prim, count, ty, ib, ib_off, instances, 0, 0);
}
#[allow(clippy::too_many_arguments)]
extern "C" fn re_draw_indexed_base(this: Id, _: Sel, prim: u64, count: u64, ty: u64, ib: Id, ib_off: u64, instances: u64, base_vertex: i64, base_instance: u64) {
    let g = gpu();
    let e = enc(this);
    let Some(b) = buffer(ib) else { return };
    flush(g, e);
    set_topology(g, e, prim as u32);
    if e.b.index != (b.buf, ib_off, ty as u32) {
        e.b.index = (b.buf, ib_off, ty as u32);
        call!(g.f, cmd_bind_index_buffer(e.cmd, b.buf, ib_off, ty as u32));
    }
    call!(g.f, cmd_draw_indexed(e.cmd, count as u32, instances.max(1) as u32, 0, base_vertex as i32, base_instance as u32));
    if e.cut.is_some() {
        cut(g, e);
    }
    if e.record {
        record(e, prim, Some(e.b.index), [count as u32, instances.max(1) as u32, 0, base_vertex as i32 as u32, base_instance as u32]);
    }
}

extern "C" fn enc_end(this: Id, _: Sel) {
    let g = gpu();
    let e = enc(this);
    if e.drawable && objects::debug() {
        static LAST: Mutex<Vec<(u32, u32, u64, u64)>> = Mutex::new(Vec::new());
        let mut last = LAST.lock().unwrap();
        if *last != e.bound {
            let list: Vec<String> = e.bound.iter().map(|(w, h, u, f)| format!("{w}x{h} usage {u:#x} format {f}")).collect();
            eprintln!("starlight-rt: drawable pass samples (in order): {}", list.join(", "));
            *last = std::mem::take(&mut e.bound);
        }
    }
    match e.kind {
        b'r' => {
            if e.query_open {
                call!(g.f, cmd_end_query(e.cmd, e.queries, e.query_count - 1));
                e.query_open = false;
            }
            call!(g.f, cmd_end_rendering(e.cmd));
            super::motion::add(e.cmd, &mut e.draws);
            if let Some(vb) = buffer(e.visibility) {
                for &(q, offset) in &e.pending_queries {
                    call!(g.f, cmd_copy_query_pool_results(e.cmd, e.queries, q, 1, vb.buf, offset, 8, 1 | 2)); // 64-bit, wait
                }
            }
        }
        _ => {}
    }
    e.kind = 0;
}

// Compute

extern "C" fn cb_compute_encoder(this: Id, _: Sel) -> Id {
    new_encoder(this, b'c', "StarlightMTLComputeCommandEncoder").0
}
extern "C" fn ce_set_pipeline(this: Id, _: Sel, p: Id) {
    let e = enc(this);
    e.compute_pipeline = p;
    e.b.dirty = true;
}
extern "C" fn ce_buffer(this: Id, _: Sel, buf: Id, offset: u64, index: u64) {
    set_buffer(this, 0, buf, offset, index);
}
extern "C" fn ce_offset(this: Id, _: Sel, offset: u64, index: u64) {
    set_offset(this, 0, offset, index);
}
extern "C" fn ce_bytes(this: Id, _: Sel, bytes: *const u8, len: u64, index: u64) {
    let g = gpu();
    let e = enc(this);
    let b = objects::make_buffer(g, len, 0x10 | 0x20, true);
    unsafe { std::ptr::copy_nonoverlapping(bytes, b.ptr, len as usize) };
    if index == 0 && len >= 816 && let Some(inv) = super::vres::globals(b.ptr) {
        unsafe { std::ptr::write_unaligned(b.ptr.add(800).cast::<[f32; 2]>(), inv) };
    }
    e.b.bufs[0][(index as usize).min(30)] = BufBind { buf: b.buf, offset: 0, size: len.max(16), ptr: b.ptr as usize };
    e.b.dirty = true;
    cb(e.cmdbuf).transient.push(Box::new(move |_| drop(b)));
}
extern "C" fn ce_texture(this: Id, _: Sel, t: Id, i: u64) {
    set_texture(this, 0, t, i);
}
extern "C" fn ce_sampler(this: Id, _: Sel, s: Id, i: u64) {
    set_sampler(this, 0, s, i);
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Size3 {
    w: u64,
    h: u64,
    d: u64,
}
extern "C" fn ce_dispatch(this: Id, _: Sel, groups: Size3, threads: Size3) {
    let g = gpu();
    let e = enc(this);
    let Some(p) = state::<ComputePipeline>(e.compute_pipeline) else { return };
    let pipeline = p.variant([threads.w as u32, threads.h as u32, threads.d as u32]);
    call!(g.f, cmd_bind_pipeline(e.cmd, 1, pipeline));
    e.b.dirty = true; // push descriptors are per bind point; re-push after a pipeline change
    flush(g, e);
    let (mut gx, mut gy) = (groups.w as u32, groups.h as u32);
    if let Some((sx, sy)) = e.vscale {
        (gx, gy) = ((gx as f32 * sx).ceil() as u32, (gy as f32 * sy).ceil() as u32);
    }
    call!(g.f, cmd_dispatch(e.cmd, gx, gy, groups.d as u32));
}

// Blit

extern "C" fn cb_blit_encoder(this: Id, _: Sel) -> Id {
    new_encoder(this, b'b', "StarlightMTLBlitCommandEncoder").0
}
extern "C" fn be_copy_buffer(this: Id, _: Sel, src: Id, so: u64, dst: Id, d_o: u64, size: u64) {
    let (Some(s), Some(d)) = (buffer(src), buffer(dst)) else { return };
    let r = BufferCopy { src_offset: so, dst_offset: d_o, size };
    call!(gpu().f, cmd_copy_buffer(enc(this).cmd, s.buf, d.buf, 1, &r));
    global_barrier(gpu(), enc(this).cmd);
}
#[allow(clippy::too_many_arguments)]
extern "C" fn be_buffer_to_texture(this: Id, _: Sel, src: Id, so: u64, bpr: u64, bpi: u64, size: Size3, dst: Id, slice: u64, level: u64, origin: Size3) {
    let (Some(s), Some(t)) = (buffer(src), texture(dst)) else { return };
    let r = Region { x: origin.w, y: origin.h, z: origin.d, w: size.w, h: size.h, d: size.d };
    let (row, rows, sub, off, ext) = copy_region(t, r, level as u32, slice as u32, bpr, bpi);
    let c = BufferImageCopy { buffer_offset: so, buffer_row_length: row, buffer_image_height: rows, image_subresource: sub, image_offset: off, image_extent: ext };
    call!(gpu().f, cmd_copy_buffer_to_image(enc(this).cmd, s.buf, t.image, GENERAL, 1, &c));
    global_barrier(gpu(), enc(this).cmd);
}
#[allow(clippy::too_many_arguments)]
extern "C" fn be_texture_to_buffer(this: Id, _: Sel, src: Id, slice: u64, level: u64, origin: Size3, size: Size3, dst: Id, d_o: u64, bpr: u64, bpi: u64) {
    let (Some(t), Some(d)) = (texture(src), buffer(dst)) else { return };
    let r = Region { x: origin.w, y: origin.h, z: origin.d, w: size.w, h: size.h, d: size.d };
    let (row, rows, sub, off, ext) = copy_region(t, r, level as u32, slice as u32, bpr, bpi);
    let c = BufferImageCopy { buffer_offset: d_o, buffer_row_length: row, buffer_image_height: rows, image_subresource: sub, image_offset: off, image_extent: ext };
    call!(gpu().f, cmd_copy_image_to_buffer(enc(this).cmd, t.image, GENERAL, d.buf, 1, &c));
    global_barrier(gpu(), enc(this).cmd);
}
#[allow(clippy::too_many_arguments)]
extern "C" fn be_texture_to_texture(this: Id, _: Sel, src: Id, ss: u64, sl: u64, so: Size3, size: Size3, dst: Id, ds: u64, dl: u64, d_o: Size3) {
    let (Some(s), Some(d)) = (texture(src), texture(dst)) else { return };
    let sub = |t: &Texture, slice: u64, level: u64| ImageSubresourceLayers {
        aspect_mask: if t.aspect == 6 { 6 } else { t.aspect }, mip_level: level as u32,
        base_array_layer: if t.ty == 7 { 0 } else { slice as u32 }, layer_count: 1 };
    let c = ImageCopy {
        src_subresource: sub(s, ss, sl), src_offset: Offset3D { x: so.w as i32, y: so.h as i32, z: so.d as i32 },
        dst_subresource: sub(d, ds, dl), dst_offset: Offset3D { x: d_o.w as i32, y: d_o.h as i32, z: d_o.d as i32 },
        // (Copies into or out of `vres` textures are clamped below to their real size.)
        // Metal gives block-rounded sizes for compressed mips smaller than a block; Vulkan wants the mip edge.
        extent: Extent3D {
            width: (size.w as u32).min((s.width >> sl).max(1).saturating_sub(so.w as u32)).min((d.width >> dl).max(1).saturating_sub(d_o.w as u32)),
            height: (size.h as u32).min((s.height >> sl).max(1).saturating_sub(so.h as u32)).min((d.height >> dl).max(1).saturating_sub(d_o.h as u32)),
            depth: size.d.max(1) as u32,
        },
    };
    call!(gpu().f, cmd_copy_image(enc(this).cmd, s.image, GENERAL, d.image, GENERAL, 1, &c));
    global_barrier(gpu(), enc(this).cmd);
}
extern "C" fn be_texture_levels(this: Id, _: Sel, src: Id, ss: u64, sl: u64, dst: Id, ds: u64, dl: u64, slices: u64, levels: u64) {
    let (Some(s), Some(d)) = (texture(src), texture(dst)) else { return };
    let mut regions = Vec::new();
    for l in 0..levels as u32 {
        let (sw, sh, sd) = ((s.width >> (sl as u32 + l)).max(1), (s.height >> (sl as u32 + l)).max(1), (s.depth >> (sl as u32 + l)).max(1));
        let aspect = if s.aspect == 6 { 6 } else { s.aspect };
        regions.push(ImageCopy {
            src_subresource: ImageSubresourceLayers { aspect_mask: aspect, mip_level: sl as u32 + l, base_array_layer: ss as u32, layer_count: slices as u32 },
            src_offset: Offset3D { x: 0, y: 0, z: 0 },
            dst_subresource: ImageSubresourceLayers { aspect_mask: aspect, mip_level: dl as u32 + l, base_array_layer: ds as u32, layer_count: slices as u32 },
            dst_offset: Offset3D { x: 0, y: 0, z: 0 },
            extent: Extent3D { width: sw, height: sh, depth: sd },
        });
    }
    call!(gpu().f, cmd_copy_image(enc(this).cmd, s.image, GENERAL, d.image, GENERAL, regions.len() as u32, regions.as_ptr()));
    global_barrier(gpu(), enc(this).cmd);
}
extern "C" fn be_generate_mipmaps(this: Id, _: Sel, tex: Id) {
    let g = gpu();
    let Some(t) = texture(tex) else { return };
    let cmd = enc(this).cmd;
    for l in 1..t.mips {
        let (w, h, d) = |l: u32| -> (i32, i32, i32) { ((t.width >> l).max(1) as i32, (t.height >> l).max(1) as i32, (t.depth >> l).max(1) as i32) }(l - 1);
        let (w2, h2, d2) = ((t.width >> l).max(1) as i32, (t.height >> l).max(1) as i32, (t.depth >> l).max(1) as i32);
        let layers = if t.ty == 7 { 1 } else { t.layers };
        let b = ImageBlit {
            src_subresource: ImageSubresourceLayers { aspect_mask: t.aspect, mip_level: l - 1, base_array_layer: 0, layer_count: layers },
            src_offsets: [Offset3D { x: 0, y: 0, z: 0 }, Offset3D { x: w, y: h, z: d }],
            dst_subresource: ImageSubresourceLayers { aspect_mask: t.aspect, mip_level: l, base_array_layer: 0, layer_count: layers },
            dst_offsets: [Offset3D { x: 0, y: 0, z: 0 }, Offset3D { x: w2, y: h2, z: d2 }],
        };
        call!(g.f, cmd_blit_image(cmd, t.image, GENERAL, t.image, GENERAL, 1, &b, 1)); // linear
        global_barrier(g, cmd);
    }
}
#[repr(C)]
pub struct Range {
    loc: u64,
    len: u64,
}
extern "C" fn be_fill(this: Id, _: Sel, buf: Id, r: Range, value: u8) {
    let Some(b) = buffer(buf) else { return };
    let word = u32::from_ne_bytes([value; 4]);
    call!(gpu().f, cmd_fill_buffer(enc(this).cmd, b.buf, r.loc & !3, r.len.div_ceil(4) * 4, word));
    global_barrier(gpu(), enc(this).cmd);
}
extern "C" fn enc_ignore1(_: Id, _: Sel, _: Id) {}
extern "C" fn enc_ignore2(_: Id, _: Sel, _: Id, _: u64) {}
extern "C" fn enc_ignore0(_: Id, _: Sel) {}
extern "C" fn enc_zero(_: Id, _: Sel) -> Id {
    0
}

pub fn register_classes() {
    let object = class_named("NSObject");
    macro_rules! m { ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] }; }
    define_class("StarlightMTLCommandQueue", object, 8, m! {
        "commandBuffer" => queue_command_buffer, "commandBufferWithUnretainedReferences" => queue_command_buffer,
        "setLabel:" => cb_ignore1, "label" => cb_zero, "device" => super::device_imp,
    }, &[]);
    define_class("StarlightMTLCommandBuffer", object, 8, m! {
        "renderCommandEncoderWithDescriptor:" => cb_render_encoder, "computeCommandEncoder" => cb_compute_encoder,
        "blitCommandEncoder" => cb_blit_encoder, "presentDrawable:" => cb_present,
        "presentDrawable:afterMinimumDuration:" => cb_present_after, "presentDrawable:atTime:" => cb_present_after,
        "addCompletedHandler:" => cb_add_completed, "addScheduledHandler:" => cb_add_scheduled, "commit" => cb_commit,
        "enqueue" => cb_ignore0, "waitUntilCompleted" => cb_wait, "waitUntilScheduled" => cb_ignore0, "status" => cb_status,
        "error" => cb_zero, "GPUStartTime" => cb_time, "GPUEndTime" => cb_time, "kernelStartTime" => cb_time,
        "kernelEndTime" => cb_time, "setLabel:" => enc_ignore1, "label" => cb_zero, "pushDebugGroup:" => enc_ignore1,
        "popDebugGroup" => cb_ignore0, "commandQueue" => cb_queue, "device" => super::device_imp,
        "retainedReferences" => cb_zero,
    }, &[]);
    let common: &[(&str, usize)] = m! {
        "endEncoding" => enc_end, "setLabel:" => cb_ignore1, "label" => enc_zero, "pushDebugGroup:" => cb_ignore1,
        "popDebugGroup" => enc_ignore0, "insertDebugSignpost:" => enc_ignore1, "device" => super::device_imp,
        "useResource:usage:" => enc_ignore2,
    };
    let render = define_class("StarlightMTLRenderCommandEncoder", object, 8, m! {
        "setRenderPipelineState:" => re_set_pipeline, "setVertexBuffer:offset:atIndex:" => re_vertex_buffer,
        "setFragmentBuffer:offset:atIndex:" => re_fragment_buffer, "setVertexBufferOffset:atIndex:" => re_vertex_offset,
        "setFragmentBufferOffset:atIndex:" => re_fragment_offset, "setVertexTexture:atIndex:" => re_vertex_texture,
        "setFragmentTexture:atIndex:" => re_fragment_texture, "setVertexSamplerState:atIndex:" => re_vertex_sampler,
        "setFragmentSamplerState:atIndex:" => re_fragment_sampler, "setDepthStencilState:" => re_depth_stencil,
        "setStencilReferenceValue:" => re_stencil_ref, "setCullMode:" => re_cull, "setFrontFacingWinding:" => re_winding,
        "setTriangleFillMode:" => re_fill, "setDepthBias:slopeScale:clamp:" => re_depth_bias, "setDepthClipMode:" => re_depth_clip,
        "setViewport:" => re_viewport, "setScissorRect:" => re_scissor, "setVisibilityResultMode:offset:" => re_visibility,
        "drawPrimitives:vertexStart:vertexCount:instanceCount:" => re_draw,
        "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:" => re_draw_base,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:" => re_draw_indexed,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:" => re_draw_indexed_base,
    }, &[]);
    let compute = define_class("StarlightMTLComputeCommandEncoder", object, 8, m! {
        "setComputePipelineState:" => ce_set_pipeline, "setBuffer:offset:atIndex:" => ce_buffer, "setBufferOffset:atIndex:" => ce_offset,
        "setBytes:length:atIndex:" => ce_bytes, "setTexture:atIndex:" => ce_texture, "setSamplerState:atIndex:" => ce_sampler,
        "dispatchThreadgroups:threadsPerThreadgroup:" => ce_dispatch,
    }, &[]);
    let blit = define_class("StarlightMTLBlitCommandEncoder", object, 8, m! {
        "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:" => be_copy_buffer,
        "copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:" => be_buffer_to_texture,
        "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:" => be_texture_to_buffer,
        "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:" => be_texture_to_texture,
        "copyFromTexture:sourceSlice:sourceLevel:toTexture:destinationSlice:destinationLevel:sliceCount:levelCount:" => be_texture_levels,
        "generateMipmapsForTexture:" => be_generate_mipmaps, "fillBuffer:range:value:" => be_fill,
        "synchronizeResource:" => enc_ignore1, "synchronizeTexture:slice:level:" => enc_ignore1,
    }, &[]);
    for c in [render, compute, blit] {
        add_methods(c, common.iter().map(|&(n, f)| (crate::objc::sel(n), f)));
    }
    let _ = std::mem::size_of::<Buffer>();
}

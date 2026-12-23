//! Metal objects other than command encoding: descriptor property bags, the device, buffers, textures,
//! samplers, depth-stencil states, libraries/functions and pipeline states.

use super::format;
use super::gpu::{self, Gpu, call, gpu};
use super::vk::*;
use crate::objc::collections::bytes_of;
use crate::objc::foundation::{nsstring, string};
use crate::objc::*;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

pub fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var("STARLIGHT_DEBUG_METAL").is_ok())
}

/// Debug timer: with STARLIGHT_DEBUG_METAL, logs calls that take longer than 4 ms.
pub struct Slow(&'static str, std::time::Instant);
impl Drop for Slow {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_secs_f64() * 1e3;
        if ms > 4.0 {
            eprintln!("starlight-rt: Metal: slow {} {ms:.1} ms", self.0);
        }
    }
}
pub fn slow(name: &'static str) -> Option<Slow> {
    debug().then(|| Slow(name, std::time::Instant::now()))
}

pub fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap_or_else(|| panic!("class {class}")))
}

// ---------------------------------------------------------------------------------------------
// Property bags: Metal descriptors are plain values. A setter "setFooBar:" stores under "fooBar";
// the getter "fooBar" reads it, else the class default. Object values are retained.

pub struct Bag {
    pub vals: HashMap<String, u64>,
    pub objs: HashMap<String, Id>,
    /// Lazily created sub-objects (colorAttachments, depthAttachment, attributes[i], ...).
    pub items: Vec<Id>,
    defaults: &'static [(&'static str, u64)],
}
impl Drop for Bag {
    fn drop(&mut self) {
        for &o in self.objs.values().chain(self.items.iter()) {
            release(o);
        }
    }
}

pub fn bag(obj: Id) -> &'static mut Bag {
    if state::<Bag>(obj).is_none() {
        let defaults = DEFAULTS.lock().unwrap().get(&class_name(isa(obj))).copied().unwrap_or(&[]);
        set_state(obj, Bag { vals: HashMap::new(), objs: HashMap::new(), items: Vec::new(), defaults });
    }
    state::<Bag>(obj).unwrap()
}
impl Bag {
    pub fn u(&self, key: &str) -> u64 {
        self.vals.get(key).copied().or_else(|| self.defaults.iter().find(|d| d.0 == key).map(|d| d.1)).unwrap_or(0)
    }
    pub fn f(&self, key: &str) -> f64 {
        f64::from_bits(self.u(key))
    }
    pub fn o(&self, key: &str) -> Id {
        self.objs.get(key).copied().unwrap_or(0)
    }
}
pub fn u(obj: Id, key: &str) -> u64 {
    if obj == 0 { 0 } else { bag(obj).u(key) }
}
pub fn f(obj: Id, key: &str) -> f64 {
    if obj == 0 { 0.0 } else { bag(obj).f(key) }
}
pub fn o(obj: Id, key: &str) -> Id {
    if obj == 0 { 0 } else { bag(obj).o(key) }
}

static DEFAULTS: std::sync::LazyLock<Mutex<HashMap<String, &'static [(&'static str, u64)]>>> = std::sync::LazyLock::new(Default::default);

fn key_of_setter(sel: Sel) -> String {
    let n = sel_name(sel);
    let n = n.strip_prefix("set").unwrap_or(&n).trim_end_matches(':');
    let mut c = n.chars();
    c.next().map(|f| f.to_lowercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
extern "C" fn bag_set_u(this: Id, sel: Sel, v: u64) {
    bag(this).vals.insert(key_of_setter(sel), v);
}
extern "C" fn bag_set_b(this: Id, sel: Sel, v: bool) {
    bag(this).vals.insert(key_of_setter(sel), v as u64);
}
extern "C" fn bag_get_u(this: Id, sel: Sel) -> u64 {
    bag(this).u(&sel_name(sel))
}
extern "C" fn bag_get_b(this: Id, sel: Sel) -> bool {
    bag(this).u(&sel_name(sel)) != 0
}
extern "C" fn bag_set_f(this: Id, sel: Sel, v: f64) {
    bag(this).vals.insert(key_of_setter(sel), v.to_bits());
}
extern "C" fn bag_get_f(this: Id, sel: Sel) -> f64 {
    bag(this).f(&sel_name(sel))
}
extern "C" fn bag_set_f32(this: Id, sel: Sel, v: f32) {
    bag(this).vals.insert(key_of_setter(sel), (v as f64).to_bits());
}
extern "C" fn bag_get_f32(this: Id, sel: Sel) -> f32 {
    bag(this).f(&sel_name(sel)) as f32
}
extern "C" fn bag_set_o(this: Id, sel: Sel, v: Id) {
    let old = bag(this).objs.insert(key_of_setter(sel), retain(v));
    if let Some(old) = old {
        release(old);
    }
}
extern "C" fn bag_get_o(this: Id, sel: Sel) -> Id {
    bag(this).o(&sel_name(sel))
}
/// A sub-object created on first access ("depthAttachment" of a render pass, ...).
fn sub(this: Id, key: &str, class: &str) -> Id {
    let b = bag(this);
    if let Some(&x) = b.objs.get(key) {
        return x;
    }
    let x = new_of(class);
    b.objs.insert(key.to_owned(), x);
    x
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClearColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}
extern "C" fn set_clear_color(this: Id, _: Sel, c: ClearColor) {
    let b = bag(this);
    for (k, v) in [("clearR", c.r), ("clearG", c.g), ("clearB", c.b), ("clearA", c.a)] {
        b.vals.insert(k.into(), v.to_bits());
    }
}
extern "C" fn clear_color(this: Id, _: Sel) -> ClearColor {
    let b = bag(this);
    ClearColor { r: b.f("clearR"), g: b.f("clearG"), b: b.f("clearB"), a: b.f("clearA") }
}

/// Indexed sub-objects (colorAttachments[i], attributes[i], layouts[i]): an array object whose elements
/// are created on first access.
fn indexed(this: Id, key: &str) -> Id {
    sub(this, key, "StarlightMTLIndexed")
}
extern "C" fn indexed_at(this: Id, _: Sel, i: usize) -> Id {
    let b = bag(this);
    let class = ELEMENT_CLASS.lock().unwrap().get(&(this as usize)).cloned().unwrap_or_default();
    while b.items.len() <= i {
        b.items.push(new_of(&class));
    }
    b.items[i]
}
extern "C" fn indexed_set(this: Id, _: Sel, obj: Id, i: usize) {
    let item = indexed_at(this, 0, i);
    // Copy the values (Metal copies descriptors on assignment).
    if obj != 0 {
        let src = bag(obj);
        let dst = bag(item);
        dst.vals = src.vals.clone();
        for (k, &v) in &src.objs {
            if let Some(old) = dst.objs.insert(k.clone(), retain(v)) {
                release(old);
            }
        }
    }
}
static ELEMENT_CLASS: std::sync::LazyLock<Mutex<HashMap<usize, String>>> = std::sync::LazyLock::new(Default::default);
fn indexed_of(this: Id, key: &str, element: &str) -> Id {
    let a = indexed(this, key);
    ELEMENT_CLASS.lock().unwrap().insert(a, element.to_owned());
    a
}
pub fn item(array: Id, i: usize) -> Id {
    let b = bag(array);
    b.items.get(i).copied().unwrap_or(0)
}

extern "C" fn rpd_color_attachments(this: Id, _: Sel) -> Id {
    indexed_of(this, "colorAttachments", "MTLRenderPassColorAttachmentDescriptor")
}
extern "C" fn rpd_depth(this: Id, _: Sel) -> Id {
    sub(this, "depthAttachment", "MTLRenderPassDepthAttachmentDescriptor")
}
extern "C" fn rpd_stencil(this: Id, _: Sel) -> Id {
    sub(this, "stencilAttachment", "MTLRenderPassStencilAttachmentDescriptor")
}
extern "C" fn rpd_new(cls: Id, _: Sel) -> Id {
    autorelease(create_instance(cls as *mut Class))
}
extern "C" fn pipe_color_attachments(this: Id, _: Sel) -> Id {
    indexed_of(this, "colorAttachments", "MTLRenderPipelineColorAttachmentDescriptor")
}
extern "C" fn vd_attributes(this: Id, _: Sel) -> Id {
    indexed_of(this, "attributes", "MTLVertexAttributeDescriptor")
}
extern "C" fn vd_layouts(this: Id, _: Sel) -> Id {
    indexed_of(this, "layouts", "MTLVertexBufferLayoutDescriptor")
}
extern "C" fn ds_front(this: Id, _: Sel) -> Id {
    sub(this, "frontFaceStencil", "MTLStencilDescriptor")
}
extern "C" fn ds_back(this: Id, _: Sel) -> Id {
    sub(this, "backFaceStencil", "MTLStencilDescriptor")
}
extern "C" fn copy_bag(this: Id, _: Sel, _zone: Id) -> Id {
    let n = create_instance(isa(this));
    let src = bag(this);
    let dst = bag(n);
    dst.vals = src.vals.clone();
    for (k, &v) in &src.objs {
        dst.objs.insert(k.clone(), retain(v));
    }
    n
}

pub fn bag_getter(boolean: bool) -> usize {
    if boolean { bag_get_b as *const () as usize } else { bag_get_u as *const () as usize }
}
pub fn bag_setter(boolean: bool) -> usize {
    if boolean { bag_set_b as *const () as usize } else { bag_set_u as *const () as usize }
}
pub fn bag_getter_f() -> usize {
    bag_get_f as *const () as usize
}
pub fn bag_setter_f() -> usize {
    bag_set_f as *const () as usize
}

// ---------------------------------------------------------------------------------------------
// Device

extern "C" fn dev_name(_: Id, _: Sel) -> Id {
    autorelease(nsstring(&gpu().device_name()))
}
extern "C" fn dev_yes(_: Id, _: Sel) -> bool {
    true
}
extern "C" fn dev_no(_: Id, _: Sel) -> bool {
    false
}
/// MTLGPUFamily: Common1-3 (3001-3003) and Mac2 (2002) yes; Apple (1001+) and Metal3 (5001) no.
extern "C" fn dev_supports_family(_: Id, _: Sel, family: i64) -> bool {
    matches!(family, 2001 | 2002 | 3001..=3003)
}
/// MTLFeatureSet macOS_GPUFamily1_v1..v4 (10000-10003), macOS_GPUFamily2_v1 (10005).
extern "C" fn dev_supports_feature_set(_: Id, _: Sel, set: u64) -> bool {
    matches!(set, 10000..=10005)
}
extern "C" fn dev_supports_samples(_: Id, _: Sel, n: u64) -> bool {
    matches!(n, 1 | 2 | 4 | 8)
}
extern "C" fn dev_working_set(_: Id, _: Sel) -> u64 {
    crate::shims::iokit::vram_bytes() as u64
}
extern "C" fn dev_allocated(_: Id, _: Sel) -> u64 {
    ALLOCATED.load(std::sync::atomic::Ordering::Relaxed)
}
extern "C" fn dev_max_buffer(_: Id, _: Sel) -> u64 {
    1 << 31
}
extern "C" fn dev_arg_buffers(_: Id, _: Sel) -> u64 {
    0 // MTLArgumentBuffersTier1
}
#[repr(C)]
pub struct MtlSize {
    pub w: u64,
    pub h: u64,
    pub d: u64,
}
extern "C" fn dev_max_threads(_: Id, _: Sel) -> MtlSize {
    MtlSize { w: 1024, h: 1024, d: 64 }
}
static ALLOCATED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ---------------------------------------------------------------------------------------------
// Buffers

pub struct Buffer {
    pub buf: u64,
    // (ptr is the persistent mapping of `mem`, valid on any thread)
    pub mem: u64,
    pub size: u64,
    pub ptr: *mut u8,
    pub storage: u64,
    /// Slot in a shared block (memory type, size class, offset) for small buffers; None: `mem` is the buffer's own.
    slot: Option<(u32, u64, u64)>,
}
unsafe impl Send for Buffer {}
impl Drop for Buffer {
    fn drop(&mut self) {
        let (buf, mem, size, slot, ptr) = (self.buf, self.mem, self.size, self.slot, self.ptr as usize);
        gpu().retire(move |g| {
            call!(g.f, destroy_buffer(g.device, buf, gpu::null()));
            match slot {
                Some((ty, class, offset)) => SLABS.lock().unwrap().entry((ty, class)).or_default().push((mem, offset, ptr)),
                None => call!(g.f, free_memory(g.device, mem, gpu::null())),
            }
            ALLOCATED.fetch_sub(size, std::sync::atomic::Ordering::Relaxed);
        });
    }
}

/// Small buffers live in shared 1 MiB blocks, one size class (power of two) per block: Roblox creates and drops
/// about 200 tiny buffers a second, and a vkAllocateMemory each stalled frames (and counts against
/// maxMemoryAllocationCount). Free slots per (memory type, class): (memory, offset, mapped pointer or 0).
/// ponytail: blocks are never freed; the peak of small buffers stays allocated.
type FreeSlots = HashMap<(u32, u64), Vec<(u64, u64, usize)>>;
static SLABS: std::sync::LazyLock<Mutex<FreeSlots>> = std::sync::LazyLock::new(Default::default);
const SLAB_BLOCK: u64 = 1 << 20;
const SLAB_MAX: u64 = 64 << 10;

/// A free slot of `class` bytes for buffers that want memory type `ty` (a full VRAM puts new blocks in RAM: same key).
fn slab_slot(g: &Gpu, bits: u32, ty: u32, class: u64, host: bool) -> (u64, u64, usize) {
    let mut slabs = SLABS.lock().unwrap();
    let free = slabs.entry((ty, class)).or_default();
    if free.is_empty() {
        let mem = g.allocate_in(SLAB_BLOCK, bits, ty);
        let mut ptr = std::ptr::null_mut::<c_void>();
        if host {
            call!(g.f, map_memory(g.device, mem, 0, u64::MAX, 0, &mut ptr));
        }
        free.extend((0..SLAB_BLOCK / class).rev().map(|i| (mem, i * class, if ptr.is_null() { 0 } else { ptr as usize + (i * class) as usize })));
    }
    free.pop().unwrap()
}
pub fn buffer(obj: Id) -> Option<&'static mut Buffer> {
    state::<Buffer>(obj)
}

pub fn make_buffer(g: &Gpu, size: u64, usage: u32, host: bool) -> Buffer {
    let size = size.max(16);
    let bci = BufferCreateInfo { size, usage, ..Default::default() };
    let mut buf = 0;
    gpu::check("vkCreateBuffer", call!(g.f, create_buffer(g.device, &bci, gpu::null(), &mut buf))).unwrap();
    let mut req: MemoryRequirements = unsafe { std::mem::zeroed() };
    call!(g.f, get_buffer_memory_requirements(g.device, buf, &mut req));
    use gpu::{MEMORY_DEVICE_LOCAL as DL, MEMORY_HOST_COHERENT as HC, MEMORY_HOST_VISIBLE as HV};
    let (want, fallback) = if host { (DL | HV | HC, HV | HC) } else { (DL, 0) };
    ALLOCATED.fetch_add(size, std::sync::atomic::Ordering::Relaxed);
    let storage = if host { 0 } else { 2 };
    let class = req.size.next_power_of_two().max(256);
    if class <= SLAB_MAX && req.alignment <= class {
        let ty = g.memory_type(req.memory_type_bits, want, fallback);
        let (mem, offset, ptr) = slab_slot(g, req.memory_type_bits, ty, class, host);
        if ptr != 0 {
            // New Metal buffers read as zero; a reused slot holds the last owner's data.
            unsafe { std::ptr::write_bytes(ptr as *mut u8, 0, class as usize) };
        }
        call!(g.f, bind_buffer_memory(g.device, buf, mem, offset));
        return Buffer { buf, mem, size, ptr: ptr as *mut u8, storage, slot: Some((ty, class, offset)) };
    }
    let mem = g.allocate(&req, want, fallback);
    call!(g.f, bind_buffer_memory(g.device, buf, mem, 0));
    let mut ptr = std::ptr::null_mut::<c_void>();
    if host {
        call!(g.f, map_memory(g.device, mem, 0, u64::MAX, 0, &mut ptr));
    }
    Buffer { buf, mem, size, ptr: ptr.cast(), storage, slot: None }
}

const BUFFER_USAGE_ALL: u32 = 0x1 | 0x2 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100; // transfer, uniform, storage, index, vertex, indirect

extern "C" fn dev_new_buffer(_: Id, _: Sel, length: u64, options: u64) -> Id {
    let _t = slow("newBuffer");
    // MTLResourceStorageMode in bits 4..7: Shared 0, Managed 1, Private 2, Memoryless 3.
    let private = (options >> 4) & 0xf == 2;
    let b = make_buffer(gpu(), length, BUFFER_USAGE_ALL, !private);
    if debug() {
        eprintln!("starlight-rt: Metal buffer {length} options {options:#x} -> {:p}", b.ptr);
    }
    let mut b = b;
    b.storage = (options >> 4) & 0xf;
    let obj = new_of("StarlightMTLBuffer");
    set_state(obj, b);
    obj
}
extern "C" fn dev_new_buffer_bytes(this: Id, s: Sel, bytes: *const u8, length: u64, options: u64) -> Id {
    let obj = dev_new_buffer(this, s, length, options & !0xf0);
    let b = buffer(obj).unwrap();
    unsafe { std::ptr::copy_nonoverlapping(bytes, b.ptr, length as usize) };
    obj
}
extern "C" fn buf_contents(this: Id, _: Sel) -> *mut u8 {
    buffer(this).map_or(std::ptr::null_mut(), |b| b.ptr)
}
extern "C" fn buf_storage(this: Id, _: Sel) -> u64 {
    buffer(this).map_or(0, |b| b.storage)
}
extern "C" fn tex_storage(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.storage)
}
extern "C" fn buf_length(this: Id, _: Sel) -> u64 {
    buffer(this).map_or(0, |b| b.size)
}
extern "C" fn ignore1(_: Id, _: Sel, _: usize) {}
extern "C" fn ignore0(_: Id, _: Sel) {}
extern "C" fn ret_self(this: Id, _: Sel) -> Id {
    this
}
extern "C" fn ret_zero(_: Id, _: Sel) -> usize {
    0
}
extern "C" fn ret_device(_: Id, _: Sel) -> Id {
    super::device()
}

// ---------------------------------------------------------------------------------------------
// Textures. Every image lives in VK_IMAGE_LAYOUT_GENERAL (no layout tracking); swapchain images are
// transitioned around presentation only.

pub struct Texture {
    pub image: u64,
    pub view: u64,
    pub mem: u64,
    pub format: u64,
    pub vk_format: u32,
    pub ty: u64,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub layers: u32,
    pub samples: u32,
    pub usage: u64,
    pub aspect: u32,
    /// Swapchain image: owned by the swapchain.
    pub borrowed: bool,
    /// The CPU writes into it directly (host image copy), without a staging buffer.
    pub host_copy: bool,
    pub storage: u64,
    /// Size Roblox asked for when `vres` made it smaller (Roblox keeps seeing this one).
    pub virt: Option<(u32, u32)>,
}
impl Drop for Texture {
    fn drop(&mut self) {
        let (image, view, mem, borrowed) = (self.image, self.view, self.mem, self.borrowed);
        gpu().retire(move |g| {
            call!(g.f, destroy_image_view(g.device, view, gpu::null()));
            if !borrowed {
                call!(g.f, destroy_image(g.device, image, gpu::null()));
                call!(g.f, free_memory(g.device, mem, gpu::null()));
            }
        });
    }
}
pub fn texture(obj: Id) -> Option<&'static mut Texture> {
    state::<Texture>(obj)
}

/// MTLTextureType → (VkImageType, VkImageViewType, cube flag).
fn tex_types(ty: u64) -> (u32, u32, bool) {
    match ty {
        0 => (0, 0, false),  // 1D
        1 => (0, 4, false),  // 1DArray
        2 => (1, 1, false),  // 2D
        3 => (1, 5, false),  // 2DArray
        4 => (1, 1, false),  // 2DMultisample
        5 => (1, 3, true),   // Cube
        6 => (1, 6, true),   // CubeArray
        7 => (2, 2, false),  // 3D
        8 => (1, 5, false),  // 2DMultisampleArray
        _ => (1, 1, false),
    }
}

pub fn make_view(g: &Gpu, t: &Texture, format: u64, ty: u64, mips: (u32, u32), layers: (u32, u32)) -> u64 {
    let (vkf, _, _) = format::pixel(format).unwrap_or((t.vk_format, 4, 1));
    let a8 = format == 1;
    let mut aspect = format::aspect(format);
    if aspect == 6 {
        aspect = 2; // sampled depth+stencil: the depth aspect
    }
    let vci = ImageViewCreateInfo {
        image: t.image,
        view_type: tex_types(ty).1,
        format: vkf,
        components: if a8 { ComponentMapping { r: 1, g: 1, b: 1, a: 3 } } else { ComponentMapping { r: 0, g: 0, b: 0, a: 0 } },
        subresource_range: ImageSubresourceRange { aspect_mask: aspect, base_mip_level: mips.0, level_count: mips.1, base_array_layer: layers.0, layer_count: layers.1 },
        ..Default::default()
    };
    let mut view = 0;
    gpu::check("vkCreateImageView", call!(g.f, create_image_view(g.device, &vci, gpu::null(), &mut view))).unwrap();
    view
}

/// `device` 0: one of our own textures (upscale, temporal, overlay), which `vres` leaves at the size asked for.
pub extern "C" fn dev_new_texture(device: Id, _: Sel, desc: Id) -> Id {
    let _t = slow("newTexture");
    let g = gpu();
    let d = bag(desc);
    let format = d.u("pixelFormat");
    let Some((vkf, _, _)) = format::pixel(format) else {
        eprintln!("starlight-rt: Metal: unsupported pixel format {format}");
        return 0;
    };
    let ty = d.u("textureType");
    let (image_type, _, cube) = tex_types(ty);
    let samples = d.u("sampleCount").max(1) as u32;
    let mut layers = d.u("arrayLength").max(1) as u32;
    if cube {
        layers *= 6;
    }
    let (w, h, dep) = (d.u("width").max(1) as u32, d.u("height").max(1) as u32, d.u("depth").max(1) as u32);
    let mips = d.u("mipmapLevelCount").max(1) as u32;
    let usage_mtl = d.u("usage");
    let virt = super::vres::shrink(w, h, usage_mtl).filter(|_| device != 0 && dep == 1 && mips == 1).map(|real| (real, (w, h)));
    let (w, h) = virt.map_or((w, h), |v| v.0);
    let depth = format::is_depth(format) || format::has_stencil(format);
    // Every texture can be sampled, copied and (by format) rendered to; storage only when asked.
    let mut usage = 0x1 | 0x2 | 0x4; // transfer src/dst, sampled
    let compressed = format::pixel(format).is_some_and(|p| p.2 > 1);
    if !compressed {
        usage |= if depth { 0x20 } else { 0x10 };
    }
    if usage_mtl & 2 != 0 && samples == 1 && !depth {
        usage |= 0x8; // storage
    }
    let create = |usage: u32| {
        let ici = ImageCreateInfo {
            flags: if cube { 0x10 } else { 0 } | 0x8, // cube compatible | mutable format (views with other formats)
            image_type,
            format: vkf,
            extent: Extent3D { width: w, height: h, depth: dep },
            mip_levels: mips,
            array_layers: layers,
            samples,
            usage,
            ..Default::default()
        };
        let mut image = 0;
        let r = call!(g.f, create_image(g.device, &ici, gpu::null(), &mut image));
        let mut req: MemoryRequirements = unsafe { std::mem::zeroed() };
        if r == 0 {
            call!(g.f, get_image_memory_requirements(g.device, image, &mut req));
        }
        (r, image, req)
    };
    // With VK_IMAGE_USAGE_HOST_TRANSFER_BIT first, if the image can still lie in the GPU's main memory then.
    let direct = (g.host_image_copy && samples == 1).then(|| create(usage | 0x400000)).filter(|&(r, image, ref req)| {
        let fits = r == 0 && g.in_main_memory(req.memory_type_bits);
        if r == 0 && !fits {
            call!(g.f, destroy_image(g.device, image, gpu::null()));
        }
        fits
    });
    let host_copy = direct.is_some();
    let (r, image, req) = direct.unwrap_or_else(|| create(usage));
    if r != 0 {
        eprintln!("starlight-rt: Metal: vkCreateImage {w}x{h}x{dep} format {format} usage {usage:#x} failed ({})", r as i32);
        return 0;
    }
    let mem = g.allocate(&req, gpu::MEMORY_DEVICE_LOCAL, 0);
    call!(g.f, bind_image_memory(g.device, image, mem, 0));
    let mut t = Texture { image, view: 0, mem, format, vk_format: vkf, ty, width: w, height: h, depth: dep, mips, layers,
                          samples, usage: usage_mtl, aspect: format::aspect(format), borrowed: false, host_copy,
                          storage: d.u("storageMode"), virt: virt.map(|v| v.1) };
    t.view = make_view(g, &t, format, ty, (0, mips), (0, layers));
    super::encode::initial_layout(g, &t, host_copy);
    let obj = new_of("StarlightMTLTexture");
    set_state(obj, t);
    obj
}

extern "C" fn tex_width(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.virt.map_or(t.width, |v| v.0) as u64)
}
extern "C" fn tex_height(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.virt.map_or(t.height, |v| v.1) as u64)
}
extern "C" fn tex_depth(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.depth as u64)
}
extern "C" fn tex_format(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.format)
}
extern "C" fn tex_type(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.ty)
}
extern "C" fn tex_mips(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.mips as u64)
}
extern "C" fn tex_samples(this: Id, _: Sel) -> u64 {
    texture(this).map_or(1, |t| t.samples as u64)
}
extern "C" fn tex_array_length(this: Id, _: Sel) -> u64 {
    texture(this).map_or(1, |t| if tex_types(t.ty).2 { t.layers / 6 } else { t.layers } as u64)
}
extern "C" fn tex_usage(this: Id, _: Sel) -> u64 {
    texture(this).map_or(0, |t| t.usage)
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub x: u64,
    pub y: u64,
    pub z: u64,
    pub w: u64,
    pub h: u64,
    pub d: u64,
}
/// replaceRegion: a synchronous CPU upload, as Metal does for shared/managed textures.
extern "C" fn tex_replace_region(this: Id, _: Sel, r: Region, level: u64, slice: u64, bytes: *const u8, bpr: u64, bpi: u64) {
    let _t = slow("replaceRegion");
    let Some(t) = texture(this) else { return };
    super::encode::upload(gpu(), t, r, level as u32, slice as u32, bytes, bpr, bpi);
}
extern "C" fn tex_replace_region_simple(this: Id, s: Sel, r: Region, level: u64, bytes: *const u8, bpr: u64) {
    tex_replace_region(this, s, r, level, 0, bytes, bpr, 0);
}

// ---------------------------------------------------------------------------------------------
// Samplers and depth-stencil states

pub struct Sampler(pub u64);
impl Drop for Sampler {
    fn drop(&mut self) {
        let s = self.0;
        gpu().retire(move |g| call!(g.f, destroy_sampler(g.device, s, gpu::null())));
    }
}

extern "C" fn dev_new_sampler(_: Id, _: Sel, desc: Id) -> Id {
    let g = gpu();
    let d = bag(desc);
    let aniso = d.u("maxAnisotropy").max(1);
    let compare = d.u("compareFunction");
    let border = match d.u("borderColor") {
        0 => 0, // transparent black (float)
        1 => 2, // opaque black
        _ => 4, // opaque white
    };
    let sci = SamplerCreateInfo {
        mag_filter: d.u("magFilter") as u32,
        min_filter: d.u("minFilter") as u32,
        // MTLSamplerMipFilter: NotMipmapped 0, Nearest 1, Linear 2.
        mipmap_mode: (d.u("mipFilter") == 2) as u32,
        address_mode_u: format::address(d.u("sAddressMode")),
        address_mode_v: format::address(d.u("tAddressMode")),
        address_mode_w: format::address(d.u("rAddressMode")),
        anisotropy_enable: (aniso > 1) as u32,
        max_anisotropy: aniso as f32,
        compare_enable: (compare != 0 && compare != 7) as u32,
        compare_op: format::compare(compare),
        min_lod: d.f("lodMinClamp") as f32,
        max_lod: if d.u("mipFilter") == 0 { 0.25 } else { d.f("lodMaxClamp").min(1000.0) as f32 },
        mip_lod_bias: if d.u("mipFilter") == 0 { 0.0 } else { super::upscale::lod_bias() },
        border_color: border,
        unnormalized_coordinates: (d.u("normalizedCoordinates") == 0) as u32,
        ..Default::default()
    };
    let mut s = 0;
    gpu::check("vkCreateSampler", call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut s))).unwrap();
    let obj = new_of("StarlightMTLSamplerState");
    set_state(obj, Sampler(s));
    obj
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct StencilFace {
    pub fail: u32,
    pub pass: u32,
    pub depth_fail: u32,
    pub compare: u32,
    pub read_mask: u32,
    pub write_mask: u32,
}
#[derive(Clone, Copy, Default, PartialEq)]
pub struct DepthStencil {
    pub depth_compare: u32,
    pub depth_write: bool,
    pub stencil: bool,
    pub front: StencilFace,
    pub back: StencilFace,
}
fn stencil_face(desc: Id) -> (StencilFace, bool) {
    if desc == 0 {
        return (StencilFace { compare: 7, read_mask: !0, write_mask: !0, ..Default::default() }, false);
    }
    let d = bag(desc);
    let f = StencilFace {
        fail: format::stencil_op(d.u("stencilFailureOperation")),
        pass: format::stencil_op(d.u("depthStencilPassOperation")),
        depth_fail: format::stencil_op(d.u("depthFailureOperation")),
        compare: format::compare(d.u("stencilCompareFunction")),
        read_mask: d.u("readMask") as u32,
        write_mask: d.u("writeMask") as u32,
    };
    let active = f.compare != 7 || f.fail != 0 || f.pass != 0 || f.depth_fail != 0;
    (f, active)
}
extern "C" fn dev_new_depth_stencil(_: Id, _: Sel, desc: Id) -> Id {
    let d = bag(desc);
    let (front, fa) = stencil_face(d.o("frontFaceStencil"));
    let (back, ba) = stencil_face(d.o("backFaceStencil"));
    let s = DepthStencil { depth_compare: format::compare(d.u("depthCompareFunction")), depth_write: d.u("depthWriteEnabled") != 0,
                           stencil: fa || ba, front, back };
    let obj = new_of("StarlightMTLDepthStencilState");
    set_state(obj, s);
    obj
}

// ---------------------------------------------------------------------------------------------
// Libraries and functions: SPIR-V from the air2spv cache, by the library bytes' FNV-1a hash.

#[derive(Clone)]
pub struct Function {
    pub spirv: Arc<Vec<u32>>,
    /// 'v', 'f' or 'c'.
    pub stage: u8,
    /// (binding, VkDescriptorType)
    pub bindings: Vec<(u32, u32)>,
    /// Its key in air2spv's cache (0: not one of Roblox's), for its variants (`shaders::variant`).
    pub hash: u64,
}
pub struct Library(pub Option<Function>);

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// "u3" (uniform buffer 3), "r1"/"w1" (storage buffer), "t0" (sampled texture), "i0" (storage image),
/// "s2" (sampler) → (binding, descriptor type) for a stage.
pub fn binding_of(note: &str, stage: u8) -> Option<(u32, u32)> {
    let base = if stage == b'f' { 96 } else { 0 };
    let (k, i) = note.split_at(1);
    let i: u32 = i.parse().ok()?;
    Some(match k {
        "u" => (base + i, 6),
        "r" | "w" => (base + i, 7),
        "t" => (base + 32 + i, 2),
        "i" => (base + 32 + i, 3),
        "s" => (base + 64 + i, 0),
        _ => return None,
    })
}

extern "C" fn dev_new_library_data(_: Id, _: Sel, data: Id, error: *mut Id) -> Id {
    let bytes = bytes_of(data);
    let hash = fnv1a(bytes);
    let f = super::shaders::lookup(hash);
    if f.is_none() {
        eprintln!("starlight-rt: Metal: no translated shader for library {hash:016x} ({} bytes)", bytes.len());
        if !error.is_null() {
            unsafe { *error = 0 };
        }
    }
    let obj = new_of("StarlightMTLLibrary");
    set_state(obj, Library(f));
    obj
}
extern "C" fn dev_new_library_source(_: Id, _: Sel, source: Id, _options: Id, _error: *mut Id) -> Id {
    let obj = new_of("StarlightMTLLibrary");
    set_state(obj, Library(None));
    let text = string(source);
    bag(obj).vals.insert("builtins".into(), text.contains("blitTexture3D_RGBA8") as u64);
    obj
}
extern "C" fn lib_new_function(this: Id, _: Sel, name: Id) -> Id {
    let n = string(name);
    let f = match state::<Library>(this).and_then(|l| l.0.clone()) {
        Some(f) => Some(f),
        None => super::shaders::builtin(&n),
    };
    let Some(f) = f else {
        eprintln!("starlight-rt: Metal: function {n} unavailable");
        return 0;
    };
    let obj = new_of("StarlightMTLFunction");
    set_state(obj, f);
    obj
}
extern "C" fn lib_function_names(_: Id, _: Sel) -> Id {
    autorelease(crate::objc::collections::array(vec![autorelease(nsstring("main0"))]))
}
pub fn function(obj: Id) -> Option<&'static Function> {
    state::<Function>(obj).map(|f| &*f)
}

pub fn register_classes() {
    let object = class_named("NSObject");
    macro_rules! m { ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] }; }
    let mut defaults = DEFAULTS.lock().unwrap();
    // Bags: (class, unsigned props, bool props, double props, float props, object props, defaults)
    let bags: &[(&str, &[&str], &[&str], &[&str], &[&str], &[&str], &'static [(&'static str, u64)])] = &[
        ("MTLTextureDescriptor", &["textureType", "pixelFormat", "width", "height", "depth", "mipmapLevelCount", "sampleCount",
            "arrayLength", "storageMode", "usage", "cpuCacheMode", "resourceOptions", "hazardTrackingMode", "swizzle"], &[], &[], &[], &[],
            &[("textureType", 2), ("pixelFormat", 70), ("width", 1), ("height", 1), ("depth", 1), ("mipmapLevelCount", 1),
              ("sampleCount", 1), ("arrayLength", 1), ("storageMode", 1), ("usage", 1)]),
        ("MTLSamplerDescriptor", &["minFilter", "magFilter", "mipFilter", "sAddressMode", "tAddressMode", "rAddressMode",
            "maxAnisotropy", "compareFunction", "borderColor"], &["normalizedCoordinates", "supportArgumentBuffers", "lodAverage"],
            &[], &["lodMinClamp", "lodMaxClamp"], &["label"],
            &[("maxAnisotropy", 1), ("normalizedCoordinates", 1), ("lodMaxClamp", 0x47EFFFFFE0000000)]),
        ("MTLDepthStencilDescriptor", &["depthCompareFunction"], &["depthWriteEnabled"], &[], &[], &["frontFaceStencil", "backFaceStencil", "label"],
            &[("depthCompareFunction", 7)]),
        ("MTLStencilDescriptor", &["stencilCompareFunction", "stencilFailureOperation", "depthFailureOperation",
            "depthStencilPassOperation", "readMask", "writeMask"], &[], &[], &[], &[],
            &[("stencilCompareFunction", 7), ("readMask", 0xffff_ffff), ("writeMask", 0xffff_ffff)]),
        ("MTLRenderPassDescriptor", &["renderTargetArrayLength", "renderTargetWidth", "renderTargetHeight", "defaultRasterSampleCount"],
            &[], &[], &[], &["visibilityResultBuffer"], &[]),
        ("MTLRenderPassColorAttachmentDescriptor", &["level", "slice", "depthPlane", "loadAction", "storeAction", "resolveLevel",
            "resolveSlice"], &[], &[], &[], &["texture", "resolveTexture"], &[("storeAction", 1)]),
        ("MTLRenderPassDepthAttachmentDescriptor", &["level", "slice", "depthPlane", "loadAction", "storeAction"], &[], &["clearDepth"], &[],
            &["texture", "resolveTexture"], &[("clearDepth", 0x3FF0000000000000)]),
        ("MTLRenderPassStencilAttachmentDescriptor", &["level", "slice", "depthPlane", "loadAction", "storeAction", "clearStencil"],
            &[], &[], &[], &["texture", "resolveTexture"], &[]),
        ("MTLRenderPipelineDescriptor", &["depthAttachmentPixelFormat", "stencilAttachmentPixelFormat", "sampleCount",
            "rasterSampleCount", "inputPrimitiveTopology"], &["alphaToCoverageEnabled", "alphaToOneEnabled", "rasterizationEnabled"],
            &[], &[], &["vertexFunction", "fragmentFunction", "vertexDescriptor", "label"],
            &[("sampleCount", 1), ("rasterSampleCount", 1), ("rasterizationEnabled", 1)]),
        ("MTLRenderPipelineColorAttachmentDescriptor", &["pixelFormat", "sourceRGBBlendFactor", "destinationRGBBlendFactor",
            "rgbBlendOperation", "sourceAlphaBlendFactor", "destinationAlphaBlendFactor", "alphaBlendOperation", "writeMask"],
            &["blendingEnabled"], &[], &[], &[],
            &[("sourceRGBBlendFactor", 1), ("sourceAlphaBlendFactor", 1), ("writeMask", 0xf)]),
        ("MTLVertexDescriptor", &[], &[], &[], &[], &[], &[]),
        ("MTLVertexAttributeDescriptor", &["format", "offset", "bufferIndex"], &[], &[], &[], &[], &[]),
        ("MTLVertexBufferLayoutDescriptor", &["stride", "stepFunction", "stepRate"], &[], &[], &[], &[], &[("stepFunction", 1), ("stepRate", 1)]),
        ("MTLCompileOptions", &["languageVersion", "optimizationLevel"], &["fastMathEnabled"], &[], &[], &["preprocessorMacros"], &[]),
        ("MTLCaptureDescriptor", &["destination"], &[], &[], &[], &["captureObject", "outputURL"], &[]),
        ("StarlightMTLIndexed", &[], &[], &[], &[], &[], &[]),
    ];
    for &(class, us, bs, ds, fs, os, defs) in bags {
        let mut methods: Vec<(String, usize)> = Vec::new();
        let setter = |p: &str| format!("set{}{}:", p[..1].to_uppercase(), &p[1..]);
        for p in us {
            methods.push((p.to_string(), bag_get_u as *const () as usize));
            methods.push((setter(p), bag_set_u as *const () as usize));
        }
        for p in bs {
            methods.push((p.to_string(), bag_get_b as *const () as usize));
            methods.push((format!("is{}{}", p[..1].to_uppercase(), &p[1..]), bag_get_b as *const () as usize));
            methods.push((setter(p), bag_set_b as *const () as usize));
        }
        for p in ds {
            methods.push((p.to_string(), bag_get_f as *const () as usize));
            methods.push((setter(p), bag_set_f as *const () as usize));
        }
        for p in fs {
            methods.push((p.to_string(), bag_get_f32 as *const () as usize));
            methods.push((setter(p), bag_set_f32 as *const () as usize));
        }
        for p in os {
            methods.push((p.to_string(), bag_get_o as *const () as usize));
            methods.push((setter(p), bag_set_o as *const () as usize));
        }
        methods.push(("copyWithZone:".into(), copy_bag as *const () as usize));
        let list: Vec<(&str, usize)> = methods.iter().map(|(n, f)| (n.as_str(), *f)).collect();
        // Names are needed for the life of the program (define_class keeps selectors, not strings).
        let cls = class_named(class).unwrap_or_else(|| define_class(class, object, 8, &[], &[]));
        add_methods(cls, list.iter().map(|&(n, f)| (crate::objc::sel(n), f)));
        if class == "MTLRenderPassDescriptor" {
            add_methods(unsafe { (*cls).isa }, [(crate::objc::sel("renderPassDescriptor"), rpd_new as *const () as usize)]);
        }
        defaults.insert(class.to_owned(), defs);
    }
    drop(defaults);
    let extra: &[(&str, &[(&str, usize)])] = &[
        ("MTLRenderPassDescriptor", m! { "colorAttachments" => rpd_color_attachments, "depthAttachment" => rpd_depth,
            "stencilAttachment" => rpd_stencil }),
        ("MTLRenderPassColorAttachmentDescriptor", m! { "setClearColor:" => set_clear_color, "clearColor" => clear_color }),
        ("MTLRenderPipelineDescriptor", m! { "colorAttachments" => pipe_color_attachments }),
        ("MTLVertexDescriptor", m! { "attributes" => vd_attributes, "layouts" => vd_layouts }),
        ("MTLDepthStencilDescriptor", m! { "frontFaceStencil" => ds_front, "backFaceStencil" => ds_back }),
        ("StarlightMTLIndexed", m! { "objectAtIndexedSubscript:" => indexed_at, "setObject:atIndexedSubscript:" => indexed_set }),
    ];
    for &(class, methods) in extra {
        let cls = class_named(class).unwrap();
        add_methods(cls, methods.iter().map(|&(n, f)| (crate::objc::sel(n), f)));
    }
    let vd = class_named("MTLVertexDescriptor").unwrap();
    add_methods(unsafe { (*vd).isa }, [(crate::objc::sel("vertexDescriptor"), rpd_new as *const () as usize)]);

    define_class("StarlightMTLDevice", object, 8, m! {
        "name" => dev_name, "supportsFamily:" => dev_supports_family, "supportsFeatureSet:" => dev_supports_feature_set,
        "supportsTextureSampleCount:" => dev_supports_samples, "isDepth24Stencil8PixelFormatSupported" => dev_no,
        "hasUnifiedMemory" => dev_no, "isLowPower" => dev_no, "isHeadless" => dev_no, "isRemovable" => dev_no,
        "recommendedMaxWorkingSetSize" => dev_working_set, "currentAllocatedSize" => dev_allocated,
        "maxBufferLength" => dev_max_buffer, "argumentBuffersSupport" => dev_arg_buffers,
        "maxThreadsPerThreadgroup" => dev_max_threads, "areRasterOrderGroupsSupported" => dev_no,
        "supportsBCTextureCompression" => dev_yes, "isBarycentricCoordsSupported" => dev_no,
        "newBufferWithLength:options:" => dev_new_buffer, "newBufferWithBytes:length:options:" => dev_new_buffer_bytes,
        "newTextureWithDescriptor:" => dev_new_texture, "newSamplerStateWithDescriptor:" => dev_new_sampler,
        "newDepthStencilStateWithDescriptor:" => dev_new_depth_stencil,
        "newLibraryWithData:error:" => dev_new_library_data, "newLibraryWithSource:options:error:" => dev_new_library_source,
        "newRenderPipelineStateWithDescriptor:error:" => super::pipeline::dev_new_render_pipeline,
        "newComputePipelineStateWithFunction:error:" => super::pipeline::dev_new_compute_pipeline,
        "newCommandQueue" => super::encode::dev_new_queue, "newCommandQueueWithMaxCommandBufferCount:" => super::encode::dev_new_queue,
        "registryID" => ret_zero,
    }, &[]);
    define_class("StarlightMTLBuffer", object, 8, m! {
        "contents" => buf_contents, "length" => buf_length, "didModifyRange:" => ignore1, "setLabel:" => ignore1,
        "label" => ret_zero, "device" => ret_device, "storageMode" => buf_storage, "setPurgeableState:" => ret_zero,
        "allocatedSize" => buf_length,
    }, &[]);
    define_class("StarlightMTLTexture", object, 8, m! {
        "width" => tex_width, "height" => tex_height, "depth" => tex_depth, "pixelFormat" => tex_format,
        "textureType" => tex_type, "mipmapLevelCount" => tex_mips, "sampleCount" => tex_samples,
        "arrayLength" => tex_array_length, "usage" => tex_usage, "storageMode" => tex_storage, "setLabel:" => ignore1,
        "label" => ret_zero, "device" => ret_device, "isFramebufferOnly" => dev_no, "setPurgeableState:" => ret_zero,
        "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:" => tex_replace_region,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:" => tex_replace_region_simple,
        "iosurface" => ret_zero, "parentTexture" => ret_zero, "allocatedSize" => ret_zero,
    }, &[]);
    define_class("StarlightMTLSamplerState", object, 8, m! { "device" => ret_device, "label" => ret_zero }, &[]);
    define_class("StarlightMTLDepthStencilState", object, 8, m! { "device" => ret_device, "label" => ret_zero }, &[]);
    define_class("StarlightMTLLibrary", object, 8, m! {
        "newFunctionWithName:" => lib_new_function, "functionNames" => lib_function_names, "device" => ret_device, "setLabel:" => ignore1, "label" => ret_zero,
    }, &[]);
    define_class("StarlightMTLFunction", object, 8, m! { "device" => ret_device, "setLabel:" => ignore1, "label" => ret_zero }, &[]);
    let _ = (ignore0 as extern "C" fn(Id, Sel), ret_self as extern "C" fn(Id, Sel) -> Id);
}

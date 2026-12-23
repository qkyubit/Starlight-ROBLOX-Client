//! Temporal upscaling inputs (Phase 7), on with `STARLIGHT_TEMPORAL=1` (`=mv` shows the motion vectors instead of the
//! picture). Roblox has no TAA, so we supply what DLSS / FSR 2 need, without touching the client:
//! - **Jitter**: Roblox's 3D geometry passes (scene-size targets with colour and depth) get a sub-pixel viewport
//!   offset from a Halton(2,3) sequence. The camera matrices Roblox uploads stay unjittered.
//! - **Camera**: Roblox's `Globals` constant block (buffer slot 0, 992 bytes) starts with `ViewProjection`, row-major
//!   (`clip[i] = Σ m[4i+j]·p[j]`), reverse-Z. Read (never written) when a geometry pass binds it.
//! - **Depth**: the single-sample scene-size depth (Roblox's resolve of its MSAA depth, or the geometry pass depth
//!   when MSAA is off).
//! - **Motion vectors**: camera motion rebuilt from depth: unproject with this frame's matrix, project with last
//!   frame's. `motion` then adds what moving objects do by themselves; Roblox's own motion buffers do not run on desktop.

use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture, new_of, texture};
use super::vk::*;
use crate::objc::*;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::Ordering::Relaxed;

pub fn enabled() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_TEMPORAL").is_ok_and(|v| v == "1" || v == "mv") || super::dlss::available()) || super::xess::available() || super::fsr3::available()
}
fn show_mv() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    super::upscale::motion_view() || *E.get_or_init(|| cfg!(feature = "dev") && std::env::var("STARLIGHT_TEMPORAL").is_ok_and(|v| v == "mv"))
}

struct State {
    /// Frame (`layer::FRAMES`) whose camera `vp` holds; `prev` is the frame before's.
    frame: u64,
    vp: [f32; 16],
    prev: Option<[f32; 16]>,
    /// The jitter (pixels, x right, y down) applied in `frame`.
    jitter: (f32, f32),
    /// Single-sample scene depth (retained).
    depth: Id,
    /// This frame's motion vectors (x, y; in z, w what an object did by itself) and last frame's.
    mv: [Id; 2],
    /// Single-sample R32Float copy of the depth (DLSS cannot read multisampled depth).
    depth_copy: Id,
    /// (pipeline, layout, sampler) for single-sample and multisampled depth; None until built (Some(None): failed).
    pipes: [Option<Option<(u64, u64, u64)>>; 2],
    /// Last frame with a geometry pass, and with motion vectors built.
    geo_frame: u64,
    mv_frame: u64,
    /// Last frame's clip space from this frame's (column-major), for the frame's motion vectors.
    reproj: Option<[f32; 16]>,
}

static STATE: Mutex<State> = Mutex::new(State { frame: u64::MAX, vp: [0.0; 16], prev: None, jitter: (0.0, 0.0), depth: 0, mv: [0; 2], depth_copy: 0, pipes: [None, None], geo_frame: u64::MAX, mv_frame: u64::MAX, reproj: None });

pub fn frame() -> u64 {
    super::layer::FRAMES.load(Relaxed)
}

/// Radical inverse of `i` in `base`, in [0, 1).
pub fn halton(mut i: u32, base: u32) -> f32 {
    let (mut f, mut r) = (1.0, 0.0);
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

/// This frame's jitter in pixels (x right, y down), within ±0.5. 8·k² phases (NVIDIA's DLSS guide: enough samples
/// to cover every output pixel of a scene rendered at 1/k; 32 at k = 2).
pub fn jitter() -> (f32, f32) {
    static N: OnceLock<u64> = OnceLock::new();
    let n = *N.get_or_init(|| (8.0 * super::upscale::ratio().powi(2)).round().max(8.0) as u64);
    let i = (frame() % n) as u32 + 1;
    (halton(i, 2) - 0.5, halton(i, 3) - 0.5)
}

/// A render pass of `w`×`h` with these attachments starts (outside rendering, on `cmd`). True for a 3D geometry
/// pass (scene size, colour and depth), which gets jittered and records the scene depth. The first other pass after
/// a frame's geometry builds the motion vectors: Roblox later re-clears that depth for a second geometry group.
pub fn pass(g: &Gpu, cmd: usize, scene: Option<(u32, u32)>, w: u32, h: u32, has_color: bool, depth: Id) -> bool {
    if !enabled() || !super::upscale::temporal_mode() {
        return false;
    }
    let f = frame();
    let mut st = STATE.lock().unwrap();
    if scene == Some((w, h)) && has_color && texture(depth).is_some() {
        if st.depth != depth {
            if objects::debug() {
                let d = texture(depth).unwrap();
                eprintln!("starlight-rt: temporal: scene depth {:#x} {}x{} samples {} (geometry pass {w}x{h})", depth, d.width, d.height, d.samples);
            }
            if st.depth != 0 {
                release(st.depth);
            }
            st.depth = retain(depth);
        }
        st.jitter = jitter();
        st.geo_frame = f;
        return true;
    }
    if st.geo_frame == f && st.mv_frame != f {
        st.mv_frame = f;
        motion(g, cmd, &mut st);
    }
    false
}

/// This frame's motion vectors are still to be built (Roblox's later geometry groups clear the depth they come from).
pub fn motion_pending() -> bool {
    STATE.lock().unwrap().mv_frame != frame()
}

/// Roblox bound its `Globals` block (`ptr`, at least 64 bytes readable) in a geometry pass.
pub fn camera(ptr: *const f32) {
    let m: [f32; 16] = unsafe { std::ptr::read_unaligned(ptr.cast()) };
    if m[12] == 0.0 && m[13] == 0.0 && m[14] == 0.0 {
        return; // orthographic (shadows, UI): not the camera
    }
    let mut st = STATE.lock().unwrap();
    let f = frame();
    if st.frame != f {
        st.prev = (st.frame.wrapping_add(1) == f).then_some(st.vp);
        st.frame = f;
    }
    st.vp = m;
}

/// 4×4 row-major inverse (cofactors); None if singular.
pub fn inverse(m: &[f32; 16]) -> Option<[f32; 16]> {
    let m: [f64; 16] = m.map(|x| x as f64);
    let mut inv = [0f64; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15] + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15] - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15] + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14] - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15] - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15] + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15] - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14] + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15] + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15] - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15] + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14] - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11] - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11] + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11] - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10] + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];
    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    (det.abs() > 1e-30).then(|| inv.map(|x| (x / det) as f32))
}

pub fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    std::array::from_fn(|k| (0..4).map(|j| a[k / 4 * 4 + j] * b[j * 4 + k % 4]).sum())
}

const MV: &str = "
layout(local_size_x=8, local_size_y=8) in;
// reproj: clip_prev = reproj * ndc_cur (column-major here); size, jitter (pixels, y down); show: visualise.
layout(push_constant) uniform P { mat4 reproj; vec2 size; vec2 jitter; float show; } p;
#ifdef MS
layout(set=0, binding=0) uniform sampler2DMS depth;
#else
layout(set=0, binding=0) uniform sampler2D depth;
#endif
layout(set=0, binding=1, rgba16f) uniform writeonly image2D mv;
layout(set=0, binding=2, r32f) uniform writeonly image2D depth_copy;
void main() {
    ivec2 px = ivec2(gl_GlobalInvocationID.xy);
    if (px.x >= int(p.size.x) || px.y >= int(p.size.y)) return;
    float d = texelFetch(depth, px, 0).r;
    imageStore(depth_copy, px, vec4(d));
    vec2 uv = (vec2(px) + 0.5 - p.jitter) / p.size;
    vec4 q = p.reproj * vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    vec2 prev = vec2(q.x / q.w * 0.5 + 0.5, 0.5 - q.y / q.w * 0.5);
    vec2 m = (prev - uv) * p.size; // pixels, previous minus current, without jitter
    imageStore(mv, px, p.show > 0.5 ? vec4(min(d * 300.0, 1.0), clamp(0.06 + m.x * 0.05, 0.0, 0.3), clamp(0.06 + m.y * 0.05, 0.0, 0.3), 1.0) : vec4(m, 0.0, 0.0));
}
";

/// A compute pipeline of ours: (pipeline, layout). `types`: the VkDescriptorType of bindings 0, 1, …
pub fn compute(g: &Gpu, name: &str, source: &str, types: &[u32], push_size: u32) -> Option<(u64, u64)> {
    let bindings: Vec<_> = types.iter().enumerate().map(|(i, &t)| DescriptorSetLayoutBinding { binding: i as u32, descriptor_type: t, descriptor_count: 1, stage_flags: 0x20, ..Default::default() }).collect();
    let ci = DescriptorSetLayoutCreateInfo { flags: 1, binding_count: bindings.len() as u32, p_bindings: bindings.as_ptr(), ..Default::default() };
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout))).ok()?;
    let range = PushConstantRange { stage_flags: 0x20, offset: 0, size: push_size };
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, push_constant_range_count: 1, p_push_constant_ranges: &range, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout))).ok()?;
    let m = super::pipeline::module(g, &super::shaders::glsl(name, "comp", source)?);
    let ci = ComputePipelineCreateInfo {
        stage: PipelineShaderStageCreateInfo { stage: 0x20, module: m, p_name: c"main".as_ptr(), ..Default::default() },
        layout,
        ..Default::default()
    };
    let mut p = 0;
    let r = call!(g.f, create_compute_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut p));
    call!(g.f, destroy_shader_module(g.device, m, gpu::null()));
    gpu::check("vkCreateComputePipelines", r).map_err(|e| eprintln!("starlight-rt: {name}: {e}")).ok()?;
    Some((p, layout))
}

fn pipeline(g: &Gpu, ms: bool) -> Option<(u64, u64, u64)> {
    let src = format!("#version 450\n{}{MV}", if ms { "#define MS 1\n" } else { "" });
    let (p, layout) = compute(g, if ms { "temporal-mv-ms" } else { "temporal-mv" }, &src, &[1, 3, 3], 84)?;
    let sci = SamplerCreateInfo { address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, max_lod: 0.0, ..Default::default() };
    let mut s = 0;
    call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut s));
    Some((p, layout, s))
}

pub fn storage_texture(format: u64, w: u32, h: u32) -> Id {
    storage_mips(format, w, h, 1)
}
pub fn storage_mips(format: u64, w: u32, h: u32, mips: u32) -> Id {
    new_texture(format, w, h, mips, 1 | 2)
}
/// A texture that is drawn into and used by compute passes.
pub fn drawn_texture(format: u64, w: u32, h: u32) -> Id {
    new_texture(format, w, h, 1, 1 | 2 | 4)
}
fn new_texture(format: u64, w: u32, h: u32, mips: u32, usage: u64) -> Id {
    let desc = new_of("MTLTextureDescriptor");
    let b = objects::bag(desc);
    for (k, v) in [("pixelFormat", format), ("width", w as u64), ("height", h as u64), ("mipmapLevelCount", mips as u64), ("usage", usage)] {
        b.vals.insert(k.into(), v);
    }
    let tex = objects::dev_new_texture(0, 0, desc);
    release(desc);
    tex
}

/// The frame's inputs for a temporal upscaler.
pub struct Inputs {
    /// Single-sample R32Float depth (reverse-Z).
    pub depth: &'static Texture,
    pub motion: &'static Texture,
    pub jitter: (f32, f32),
    /// Roblox's `ViewProjection`, row-major, without jitter.
    pub camera: [f32; 16],
    /// No usable previous frame (first frame, a skipped frame): the upscaler must drop its history.
    pub reset: bool,
}

/// This frame's inputs for a temporal upscaler (after `pass` built the motion vectors).
pub fn inputs() -> Option<Inputs> {
    if !enabled() {
        return None;
    }
    let st = STATE.lock().unwrap();
    if st.mv_frame != frame() {
        return None;
    }
    let (depth, motion) = (texture(st.depth_copy)?, texture(st.mv[0])?);
    Some(Inputs { depth, motion, jitter: st.jitter, camera: st.vp, reset: st.prev.is_none() || st.frame != frame() })
}

/// Last frame's camera, if this frame follows on it. None: this frame has no camera of its own (menus).
pub fn previous_camera() -> Option<Option<[f32; 16]>> {
    let st = STATE.lock().unwrap();
    (st.frame == frame()).then_some(st.prev)
}

fn motion_frame(st: &State) -> Option<super::motion::Frame<'_>> {
    Some(super::motion::Frame { number: frame(), reproj: st.reproj.as_ref(), motion: texture(st.mv[0])?, past: texture(st.mv[1])?, depth: texture(st.depth_copy)?, jitter: st.jitter, show: show_mv() })
}
/// All of the frame's scene is drawn (outside rendering): completes the motion vectors and depth for the upscaler.
pub fn finish(g: &Gpu, cmd: usize) {
    let st = STATE.lock().unwrap();
    if st.mv_frame == frame() && let Some(f) = motion_frame(&st) {
        super::motion::finish(g, cmd, &f);
    }
}

/// Motion vectors from the scene depth: unproject with this frame's camera, project with the previous one.
fn motion(g: &Gpu, cmd: usize, st: &mut State) -> Option<()> {
    let depth = texture(st.depth)?;
    let ms = depth.samples > 1;
    let slot = &mut st.pipes[ms as usize];
    if slot.is_none() {
        *slot = Some(pipeline(g, ms));
    }
    let (pipe, layout, sampler) = (*slot).flatten()?;
    st.mv.swap(0, 1);
    if texture(st.mv[0]).is_none_or(|t| t.width != depth.width || t.height != depth.height) {
        for old in [st.mv[0], st.mv[1], st.depth_copy] {
            if old != 0 {
                release(old);
            }
        }
        st.mv = std::array::from_fn(|_| drawn_texture(115, depth.width, depth.height)); // RGBA16Float
        st.depth_copy = storage_texture(55, depth.width, depth.height); // R32Float
    }
    let (motion, copy) = (texture(st.mv[0])?, texture(st.depth_copy)?);
    let current = st.frame == frame();
    let reproj = match (st.prev, inverse(&st.vp)) {
        (Some(prev), Some(inv)) if current => mul(&prev, &inv),
        _ => std::array::from_fn(|i| if i % 5 == 0 { 1.0 } else { 0.0 }), // identity: zero motion
    };
    if objects::debug() {
        static BAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let bad = !reproj.iter().chain(st.vp.iter()).all(|v| v.is_finite());
        if BAD.swap(bad, Relaxed) != bad {
            eprintln!("starlight-rt: temporal: camera matrices {} (vp {:?})", if bad { "NOT finite" } else { "finite again" }, &st.vp[..4]);
        }
    }
    let mut pc = [0f32; 21];
    for r in 0..4 {
        for c in 0..4 {
            pc[c * 4 + r] = reproj[r * 4 + c]; // to column-major
        }
    }
    pc[16..21].copy_from_slice(&[depth.width as f32, depth.height as f32, st.jitter.0, st.jitter.1, if show_mv() { 1.0 } else { 0.0 }]);
    super::encode::global_barrier(g, cmd);
    call!(g.f, cmd_bind_pipeline(cmd, 1, pipe));
    let di = DescriptorImageInfo { sampler, image_view: depth.view, image_layout: 1 };
    let mi = DescriptorImageInfo { sampler: 0, image_view: motion.view, image_layout: 1 };
    let ci = DescriptorImageInfo { sampler: 0, image_view: copy.view, image_layout: 1 };
    let writes = [
        WriteDescriptorSet { dst_binding: 0, descriptor_count: 1, descriptor_type: 1, p_image_info: &di, ..Default::default() },
        WriteDescriptorSet { dst_binding: 1, descriptor_count: 1, descriptor_type: 3, p_image_info: &mi, ..Default::default() },
        WriteDescriptorSet { dst_binding: 2, descriptor_count: 1, descriptor_type: 3, p_image_info: &ci, ..Default::default() },
    ];
    call!(g.f, cmd_push_descriptor_set_khr(cmd, 1, layout, 0, 3, writes.as_ptr()));
    call!(g.f, cmd_push_constants(cmd, layout, 0x20, 0, 84, pc.as_ptr().cast()));
    call!(g.f, cmd_dispatch(cmd, depth.width.div_ceil(8), depth.height.div_ceil(8), 1));
    super::encode::global_barrier(g, cmd);
    st.reproj = (current && st.prev.is_some()).then(|| *pc.first_chunk().unwrap());
    super::motion::solid(g, cmd, &motion_frame(st)?);
    Some(())
}

pub fn showing_mv() -> bool {
    show_mv()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_and_halton() {
        // Roblox's scene matrix from a 0.751 frame (reverse-Z, near 0.1).
        let m = [0.803, 0.0, 0.0, 0.0, 0.0, 1.379, -0.37, 0.655, 0.0, 0.0, 0.0, 0.1, 0.0, -0.259, -0.966, 35.153];
        let i = inverse(&m).unwrap();
        let id = mul(&m, &i);
        for (k, v) in id.iter().enumerate() {
            assert!((v - if k % 5 == 0 { 1.0 } else { 0.0 }).abs() < 1e-4, "{id:?}");
        }
        assert_eq!(halton(1, 2), 0.5);
        assert!((halton(2, 3) - 2.0 / 3.0).abs() < 1e-6);
    }
}

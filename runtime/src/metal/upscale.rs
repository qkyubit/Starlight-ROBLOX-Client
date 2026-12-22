//! Upscaling hook (Phase 7 proof). When Roblox renders the 3D scene smaller than the drawable (its high-DPI path, see
//! `appkit::point_scale`), its final pass samples the small scene texture and stretches it bilinearly while drawing
//! the UI at full size. We spot that texture, and from the next frame on run AMD FSR 1 (EASU upscale + RCAS sharpen)
//! into a drawable-size texture before that pass, then hand the pass our texture instead. The client is untouched.
//! `STARLIGHT_UPSCALE=0` turns it off; `STARLIGHT_UPSCALE_SHARPNESS` (stops, default 0.25; 0 = sharpest).

use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture, new_of, texture};
use super::vk::*;
use crate::objc::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

const FFX_A: &str = include_str!("fsr1/ffx_a.h");
const FFX_FSR1: &str = include_str!("fsr1/ffx_fsr1.h");

fn source(pass: &str) -> String {
    let body = match pass {
        "easu" => "
#define FSR_EASU_F 1
layout(set=0, binding=0) uniform sampler2D src;
AF4 FsrEasuRF(AF2 p) { return textureGather(src, p, 0); }
AF4 FsrEasuGF(AF2 p) { return textureGather(src, p, 1); }
AF4 FsrEasuBF(AF2 p) { return textureGather(src, p, 2); }
",
        _ => "
#define FSR_RCAS_F 1
layout(set=0, binding=0) uniform sampler2D src;
AF4 FsrRcasLoadF(ASU2 p) { return texelFetch(src, p, 0); }
void FsrRcasInputF(inout AF1 r, inout AF1 g, inout AF1 b) {}
",
    };
    let call = match pass {
        "easu" => "AF3 c; FsrEasuF(c, p, pc.con0, pc.con1, pc.con2, pc.con3); \
                   imageStore(dst, ASU2(p), AF4(c, textureLod(src, (AF2(p) + 0.5) / AF2(imageSize(dst)), 0.0).a));",
        _ => "AF3 c; FsrRcasF(c.r, c.g, c.b, p, pc.con0); imageStore(dst, ASU2(p), AF4(c, texelFetch(src, ASU2(p), 0).a));",
    };
    format!(
        "#version 450\n#define A_GPU 1\n#define A_GLSL 1\n\
         layout(push_constant) uniform P {{ uvec4 con0; uvec4 con1; uvec4 con2; uvec4 con3; }} pc;\n\
         layout(set=0, binding=1, rgba16f) uniform writeonly image2D dst;\n{FFX_A}\n{body}\n{FFX_FSR1}\n\
         layout(local_size_x=64) in;\n\
         void run(AU2 p) {{ if (p.x < uint(imageSize(dst).x) && p.y < uint(imageSize(dst).y)) {{ {call} }} }}\n\
         void main() {{ AU2 g = ARmp8x8(gl_LocalInvocationID.x) + AU2(gl_WorkGroupID.x << 4u, gl_WorkGroupID.y << 4u);\n\
           run(g); run(g + AU2(8u, 0u)); run(g + AU2(0u, 8u)); run(g + AU2(8u, 8u)); }}\n")
}

struct Pipelines {
    layout: u64,
    easu: u64,
    rcas: u64,
    linear: u64,
    nearest: u64,
}

struct State {
    pipes: Option<Pipelines>,
    /// Pipelines were attempted (a failed build is not retried every frame).
    tried: bool,
    /// Roblox's scene texture (retained) last seen stretched onto a drawable.
    scene: Id,
    /// EASU output and RCAS output (MTLTextures, drawable size).
    mid: Id,
    out: Id,
}

static STATE: Mutex<State> = Mutex::new(State { pipes: None, tried: false, scene: 0, mid: 0, out: 0 });

/// Debug: 0 = DLSS or XeSS when available, 1 = FSR 1 only, 2 = off (Roblox's own stretch). `cycle` (F9) steps through them;
/// entering the first again drops its history.
static MODE: AtomicU8 = AtomicU8::new(0);
static RESET: AtomicBool = AtomicBool::new(false);
pub fn cycle() -> &'static str {
    let m = (MODE.load(Relaxed) + 1) % 3;
    MODE.store(m, Relaxed);
    if m == 0 {
        RESET.store(true, Relaxed);
    }
    ["DLSS / XeSS (history reset)", "FSR 1", "off (Roblox's stretch)"][m as usize]
}

/// Debug: logs the path the drawable pass takes, each time it changes.
fn path(what: &str) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    if objects::debug() {
        let mut last = LAST.lock().unwrap();
        if *last != what {
            eprintln!("starlight-rt: upscale: {what}");
            *last = what.into();
        }
    }
}

pub fn enabled() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_UPSCALE").map_or(true, |v| v != "0"))
}

/// Output size over scene size (2 = half-size scene).
pub fn ratio() -> f64 {
    crate::appkit::point_scale() / super::vres::scale() as f64
}

/// Texture LOD bias while the scene renders at 1/k of the drawable: textures then pick the mips they would at the
/// output size (log2(1/k), AMD's FSR 1 values and NVIDIA's DLSS guidance). Without it distant textures blur.
/// `STARLIGHT_LOD_BIAS` overrides it.
pub fn lod_bias() -> f32 {
    static B: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *B.get_or_init(|| {
        let k = ratio();
        let auto = if enabled() && k > 1.0 { -(k.log2() as f32) } else { 0.0 };
        std::env::var("STARLIGHT_LOD_BIAS").ok().and_then(|v| v.parse().ok()).unwrap_or(auto)
    })
}

/// RCAS after DLSS or XeSS, in stops (0 = sharpest, 2 = mild): `STARLIGHT_DLSS_SHARPNESS`, default 0 (user's pick on
/// Pressure, 2026-12-18); `off` skips it.
fn dlss_sharpness() -> Option<f32> {
    static S: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *S.get_or_init(|| match std::env::var("STARLIGHT_DLSS_SHARPNESS") {
        Ok(v) => v.parse().ok(),
        Err(_) => Some(0.0),
    })
}

fn sharpness() -> f32 {
    std::env::var("STARLIGHT_UPSCALE_SHARPNESS").ok().and_then(|v| v.parse().ok()).unwrap_or(0.25)
}

fn pipelines(g: &Gpu) -> Option<Pipelines> {
    let bindings = [
        DescriptorSetLayoutBinding { binding: 0, descriptor_type: 1, descriptor_count: 1, stage_flags: 0x20, ..Default::default() },
        DescriptorSetLayoutBinding { binding: 1, descriptor_type: 3, descriptor_count: 1, stage_flags: 0x20, ..Default::default() },
    ];
    let ci = DescriptorSetLayoutCreateInfo { flags: 1, binding_count: 2, p_bindings: bindings.as_ptr(), ..Default::default() };
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout))).ok()?;
    let range = PushConstantRange { stage_flags: 0x20, offset: 0, size: 64 };
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, push_constant_range_count: 1, p_push_constant_ranges: &range, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout))).ok()?;
    let compute = |name: &str| -> Option<u64> {
        let words = super::shaders::glsl(&format!("fsr1-{name}"), "comp", &source(name))?;
        let mci = ShaderModuleCreateInfo { code_size: words.len() * 4, p_code: words.as_ptr(), ..Default::default() };
        let mut m = 0;
        call!(g.f, create_shader_module(g.device, &mci, gpu::null(), &mut m));
        let ci = ComputePipelineCreateInfo {
            stage: PipelineShaderStageCreateInfo { stage: 0x20, module: m, p_name: c"main".as_ptr(), ..Default::default() },
            layout,
            ..Default::default()
        };
        let mut p = 0;
        let r = call!(g.f, create_compute_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut p));
        call!(g.f, destroy_shader_module(g.device, m, gpu::null()));
        gpu::check("vkCreateComputePipelines (fsr1)", r).ok()?;
        Some(p)
    };
    let sampler = |filter: u32| {
        let sci = SamplerCreateInfo { mag_filter: filter, min_filter: filter, address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, max_lod: 0.0, ..Default::default() };
        let mut s = 0;
        call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut s));
        s
    };
    Some(Pipelines { layout, easu: compute("easu")?, rcas: compute("rcas")?, linear: sampler(1), nearest: sampler(0) })
}

/// A drawable-size RGBA16Float texture our compute passes write and Roblox's final pass samples.
fn target(w: u32, h: u32) -> Id {
    let desc = new_of("MTLTextureDescriptor");
    let b = objects::bag(desc);
    for (k, v) in [("pixelFormat", 115u64), ("width", w as u64), ("height", h as u64), ("usage", 1 | 2)] {
        b.vals.insert(k.into(), v);
    }
    let tex = objects::dev_new_texture(0, 0, desc);
    release(desc);
    tex
}

/// One FSR pass: `(pipeline, sampler)` from `src` into `dst`.
fn dispatch(g: &Gpu, cmd: usize, p: &Pipelines, (pipeline, sampler): (u64, u64), src: &Texture, dst: &Texture, con: &[u32; 16]) {
    call!(g.f, cmd_bind_pipeline(cmd, 1, pipeline));
    let si = DescriptorImageInfo { sampler, image_view: src.view, image_layout: 1 };
    let di = DescriptorImageInfo { sampler: 0, image_view: dst.view, image_layout: 1 };
    let writes = [
        WriteDescriptorSet { dst_binding: 0, descriptor_count: 1, descriptor_type: 1, p_image_info: &si, ..Default::default() },
        WriteDescriptorSet { dst_binding: 1, descriptor_count: 1, descriptor_type: 3, p_image_info: &di, ..Default::default() },
    ];
    call!(g.f, cmd_push_descriptor_set_khr(cmd, 1, p.layout, 0, 2, writes.as_ptr()));
    call!(g.f, cmd_push_constants(cmd, p.layout, 0x20, 0, 64, con.as_ptr().cast()));
    call!(g.f, cmd_dispatch(cmd, dst.width.div_ceil(16), dst.height.div_ceil(16), 1));
}

/// Before a render pass into `color0` (`w`×`h`): if it is a drawable and we know Roblox's scene texture, upscale it
/// now (outside the pass). Returns (scene view, our view) for `substitute`.
pub fn before_pass(g: &Gpu, cmd: usize, color0: Id, w: u32, h: u32) -> Option<(u64, u64)> {
    if !enabled() || !texture(color0).is_some_and(|t| t.borrowed) {
        return None;
    }
    if MODE.load(Relaxed) == 2 {
        path("off (debug key)");
        return None;
    }
    let mut st = STATE.lock().unwrap();
    let Some(scene) = texture(st.scene) else {
        path("none: no scene texture seen yet");
        return None;
    };
    if scene.width >= w || scene.height >= h {
        path(&format!("none: scene {}x{} not smaller than drawable {w}x{h}", scene.width, scene.height));
        return None;
    }
    if !st.tried {
        st.tried = true;
        st.pipes = pipelines(g);
    }
    st.pipes.as_ref()?;
    if texture(st.out).is_none_or(|t| t.width != w || t.height != h) {
        for old in [st.mid, st.out] {
            if old != 0 {
                release(old);
            }
        }
        st.mid = target(w, h);
        st.out = target(w, h);
    }
    let temporal = super::temporal::inputs().filter(|_| MODE.load(Relaxed) == 0);
    if let Some(t) = &temporal && super::temporal::showing_mv() {
        return Some((scene.view, t.motion.view));
    }
    let (p, mid, out) = (st.pipes.as_ref()?, texture(st.mid)?, texture(st.out)?);
    let f = f32::to_bits;
    if let Some(t) = &temporal {
        // DLSS or XeSS into `mid`, then RCAS into `out` (neither sharpens by itself); without it, into `out`.
        let sharp = dlss_sharpness();
        let dst: &Texture = if sharp.is_some() { &*mid } else { &*out };
        let reset = t.reset || RESET.swap(false, Relaxed);
        let used = if super::dlss::evaluate(g, cmd, scene, t.depth, t.motion, dst, t.jitter, reset) {
            Some("DLSS")
        } else {
            super::xess::evaluate(g, cmd, scene, t.depth, t.motion, dst, t.jitter, reset).then_some("XeSS")
        };
        if let Some(name) = used {
            path(&format!("{name} {}x{} -> {w}x{h} (depth {}x{}, motion {}x{})", scene.width, scene.height, t.depth.width, t.depth.height, t.motion.width, t.motion.height));
            super::encode::global_barrier(g, cmd); // its writes → RCAS / Roblox's final pass
            if let Some(s) = sharp {
                let mut rcas = [0u32; 16];
                rcas[0] = f((-s).exp2());
                dispatch(g, cmd, p, (p.rcas, p.nearest), mid, out, &rcas);
                super::encode::global_barrier(g, cmd);
            }
            return Some((scene.view, out.view));
        }
    }
    let (iw, ih, ow, oh) = (scene.width as f32, scene.height as f32, w as f32, h as f32);
    let easu = [
        f(iw / ow), f(ih / oh), f(0.5 * iw / ow - 0.5), f(0.5 * ih / oh - 0.5),
        f(1.0 / iw), f(1.0 / ih), f(1.0 / iw), f(-1.0 / ih),
        f(-1.0 / iw), f(2.0 / ih), f(1.0 / iw), f(2.0 / ih),
        f(0.0), f(4.0 / ih), 0, 0,
    ];
    let mut rcas = [0u32; 16];
    rcas[0] = f((-sharpness()).exp2());
    path(&format!("FSR 1 {}x{} -> {w}x{h}{}", scene.width, scene.height, if temporal.is_none() && MODE.load(Relaxed) == 0 && super::temporal::enabled() { " (no temporal inputs this frame)" } else { "" }));
    super::encode::global_barrier(g, cmd); // Roblox's scene writes → our reads
    dispatch(g, cmd, p, (p.easu, p.linear), scene, mid, &easu);
    super::encode::global_barrier(g, cmd);
    dispatch(g, cmd, p, (p.rcas, p.nearest), mid, out, &rcas);
    super::encode::global_barrier(g, cmd); // our writes → Roblox's final pass
    Some((scene.view, out.view))
}

/// The size of Roblox's scene image (when smaller than the drawable), from the last frame.
pub fn scene_size() -> Option<(u32, u32)> {
    let st = STATE.lock().unwrap();
    texture(st.scene).map(|t| (t.width, t.height))
}

/// A texture bound for sampling in a drawable pass (`w`×`h`): remember it if it is a smaller scene image.
/// The first texture sampled in a drawable pass (`w`×`h`): Roblox's scene, upscaled from the next frame on, if it is
/// a smaller render target; otherwise the scene is forgotten (no stale scene after a teleport or a size change).
pub fn seen(tex: Id, w: u32, h: u32) {
    let Some(t) = texture(tex) else { return };
    // The scene colour: a render target (UI images are not), smaller than the drawable but over a quarter of its
    // width (bloom levels are smaller), same aspect within 1 %, single-sampled.
    let (a, b) = (t.width as u64 * h as u64, t.height as u64 * w as u64);
    let mut st = STATE.lock().unwrap();
    if t.usage & 4 == 0 || t.width >= w || t.height >= h || t.width * 4 <= w || t.samples > 1 || a.abs_diff(b) * 100 > a {
        if st.scene != 0 {
            if objects::debug() {
                eprintln!("starlight-rt: upscale: first texture {}x{} (usage {:#x}) is no scene: upscaling stops", t.width, t.height, t.usage);
            }
            release(st.scene);
            st.scene = 0;
        }
        return;
    }
    if st.scene != tex && tex != st.out {
        if objects::debug() {
            // Size changes at once; switches between same-size textures as a count every 5 s.
            static SWITCHES: Mutex<(u32, Option<std::time::Instant>)> = Mutex::new((0, None));
            let old = texture(st.scene).map(|o| (o.width, o.height));
            let mut sw = SWITCHES.lock().unwrap();
            sw.0 += 1;
            if old != Some((t.width, t.height)) {
                eprintln!("starlight-rt: upscale: scene texture {:#x} {}x{} (drawable {w}x{h}; was {old:?})", tex, t.width, t.height);
            } else if sw.1.is_none_or(|at| at.elapsed().as_secs() >= 5) {
                eprintln!("starlight-rt: upscale: {} scene texture switches (same size {}x{}) since the last report", sw.0, t.width, t.height);
                *sw = (0, Some(std::time::Instant::now()));
            }
        }
        if st.scene != 0 {
            release(st.scene);
        }
        st.scene = retain(tex);
    }
}

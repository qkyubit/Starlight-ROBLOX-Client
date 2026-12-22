//! Upscaling hook (Phase 7 proof). When Roblox renders the 3D scene smaller than the drawable (its high-DPI path, see
//! `appkit::point_scale`), its final pass samples the small scene texture and stretches it bilinearly while drawing
//! the UI at full size. We spot that texture, and from the next frame on run AMD FSR 1 (EASU upscale + RCAS sharpen)
//! into a drawable-size texture before that pass, then hand the pass our texture instead. The client is untouched.
//! `STARLIGHT_UPSCALE=0` turns it off; `STARLIGHT_UPSCALE_SHARPNESS` (stops, default 0.25; 0 = sharpest).

use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture, new_of, texture};
use super::temporal::{self, Inputs};
use super::vk::*;
use crate::objc::*;
use std::ffi::CStr;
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
    /// It is smaller than the drawable: something to upscale. (At native size only the effects need the scene.)
    small: bool,
    /// EASU output and RCAS output (MTLTextures, drawable size).
    mid: Id,
    out: Id,
}

static STATE: Mutex<State> = Mutex::new(State { pipes: None, tried: false, scene: 0, small: false, mid: 0, out: 0 });

/// Debug: 0 = DLSS, XeSS or FSR 3.1 when available, 1 = its motion vectors, 2 = FSR 1 only, 3 = off (Roblox's own stretch). `cycle` (F9) steps through them;
/// entering the first again drops its history.
static MODE: AtomicU8 = AtomicU8::new(0);
static RESET: AtomicBool = AtomicBool::new(false);
pub fn cycle() -> &'static str {
    let m = (MODE.load(Relaxed) + 1) % 4;
    MODE.store(m, Relaxed);
    if m == 0 {
        RESET.store(true, Relaxed);
    }
    ["DLSS / XeSS / FSR 3.1 (history reset)", "motion vectors (moving objects red, see-through ones pink)", "FSR 1", "off (Roblox's stretch)"][m as usize]
}

/// The jitter is wanted: the other modes have no history to turn it into detail, it would only shake the picture.
pub fn temporal_mode() -> bool {
    MODE.load(Relaxed) <= 1
}
pub fn motion_view() -> bool {
    MODE.load(Relaxed) == 1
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

/// RCAS after DLSS, XeSS or FSR 3.1, in stops (0 = sharpest, 2 = mild): `STARLIGHT_DLSS_SHARPNESS`, default 0 (user's pick on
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

/// Before a render pass into `color0` (`w`×`h`): if it is a drawable and we know Roblox's scene texture, upscale it and
/// apply the visual effects now (outside the pass). Returns (scene view, our view): the pass samples ours instead.
pub fn before_pass(g: &Gpu, cmd: usize, color0: Id, w: u32, h: u32) -> Option<(u64, u64)> {
    if !texture(color0).is_some_and(|t| t.borrowed) {
        return None;
    }
    super::gpu::marks::step(g, cmd, super::gpu::marks::GAME, || "the upscaler".into());
    let upscaled = upscale(g, cmd, w, h);
    super::gpu::marks::step(g, cmd, super::gpu::marks::GAME, || "visual effects of the world".into());
    let scene = texture(STATE.lock().unwrap().scene)?;
    let ours = super::effects::world(g, cmd, upscaled.unwrap_or(scene)).or(upscaled)?;
    Some((scene.view, ours.view))
}

/// The scene at the drawable's size, or None when there is nothing to upscale.
fn upscale(g: &Gpu, cmd: usize, w: u32, h: u32) -> Option<&'static Texture> {
    if !enabled() {
        return None;
    }
    if MODE.load(Relaxed) == 3 {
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
    let temporal = temporal::inputs().filter(|_| temporal_mode());
    if temporal.is_some() {
        temporal::finish(g, cmd);
    }
    if let Some(t) = &temporal && temporal::showing_mv() {
        return Some(t.motion);
    }
    let (p, mid, out) = (st.pipes.as_ref()?, texture(st.mid)?, texture(st.out)?);
    let f = f32::to_bits;
    if let Some(t) = &temporal {
        // DLSS, XeSS or FSR 3.1 into `mid`, then RCAS into `out` (neither sharpens by itself); without it, into `out`.
        let sharp = dlss_sharpness();
        let dst: &Texture = if sharp.is_some() { &*mid } else { &*out };
        let reset = t.reset || RESET.swap(false, Relaxed);
        let upscalers: [(&str, Evaluate); 3] = [("DLSS", &super::dlss::evaluate), ("XeSS", &super::xess::evaluate), ("FSR 3.1", &super::fsr3::evaluate)];
        let used = upscalers.iter().find(|u| u.1(g, cmd, scene, t, dst, reset)).map(|u| u.0);
        if let Some(name) = used {
            path(&format!("{name} {}x{} -> {w}x{h} (depth {}x{}, motion {}x{})", scene.width, scene.height, t.depth.width, t.depth.height, t.motion.width, t.motion.height));
            super::encode::global_barrier(g, cmd); // its writes → RCAS / Roblox's final pass
            if let Some(s) = sharp {
                let mut rcas = [0u32; 16];
                rcas[0] = f((-s).exp2());
                dispatch(g, cmd, p, (p.rcas, p.nearest), mid, out, &rcas);
                super::encode::global_barrier(g, cmd);
            }
            return Some(out);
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
    path(&format!("FSR 1 {}x{} -> {w}x{h}{}", scene.width, scene.height, if temporal.is_none() && temporal_mode() && temporal::enabled() { " (no temporal inputs this frame)" } else { "" }));
    super::encode::global_barrier(g, cmd); // Roblox's scene writes → our reads
    dispatch(g, cmd, p, (p.easu, p.linear), scene, mid, &easu);
    super::encode::global_barrier(g, cmd);
    dispatch(g, cmd, p, (p.rcas, p.nearest), mid, out, &rcas);
    super::encode::global_barrier(g, cmd); // our writes → Roblox's final pass
    Some(out)
}

/// The size of Roblox's scene image (when smaller than the drawable), from the last frame.
pub fn scene_size() -> Option<(u32, u32)> {
    let st = STATE.lock().unwrap();
    texture(st.scene).filter(|_| st.small).map(|t| (t.width, t.height))
}

/// The first texture sampled in a drawable pass (`w`×`h`): Roblox's scene, upscaled from the next frame on, if it is
/// a smaller render target (or, for effects on the world only, one of the drawable's size); otherwise the scene is forgotten (no stale scene after a teleport or a size change).
pub fn seen(tex: Id, w: u32, h: u32) {
    let Some(t) = texture(tex) else { return };
    // The scene colour: a render target (UI images are not), smaller than the drawable but over a quarter of its
    // width (bloom levels are smaller), same aspect within 1 %, single-sampled.
    let (a, b) = (t.width as u64 * h as u64, t.height as u64 * w as u64);
    // At native size it must also have the format of Roblox's scene (RGB10A2): full-screen UI layers are that large too.
    let native = (t.width, t.height) == (w, h) && t.format == 90 && super::effects::wants_scene();
    let mut st = STATE.lock().unwrap();
    st.small = !native;
    if t.usage & 4 == 0 || !native && (t.width >= w || t.height >= h) || t.width * 4 <= w || t.samples > 1 || a.abs_diff(b) * 100 > a {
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

/// An upscaler's `evaluate`: scene colour and inputs into the output texture, on a command buffer.
type Evaluate<'a> = &'a dyn Fn(&Gpu, usize, &Texture, &Inputs, &Texture, bool) -> bool;

/// `--xess`, `--fsr3`: with the upscaler that `switch` turns on, upscales a still, finely striped picture from 32 jittered half-size frames, with our jitter sign and with
/// the opposite one, then the same picture moving, then see-through things in front of a moving one, and prints how far each result is from the picture drawn at full
/// size (dB, higher is closer). Writes the first result to `out`.
pub fn selftest(out_path: &str, switch: &CStr, ready: &dyn Fn(&Gpu) -> bool, evaluate: Evaluate) -> Result<(), String> {
    super::headless(&[switch]);
    let g = gpu::gpu();
    if !ready(g) {
        return Err("the upscaler did not load".into());
    }
    /// Reverse-Z, near 0.1, 16:9.
    const CAMERA: [f32; 16] = [0.8, 0.0, 0.0, 0.0, 0.0, 1.42, 0.0, 0.0, 0.0, 0.0, 0.0, 0.1, 0.0, 0.0, -1.0, 0.0];
    const W: u32 = 1280;
    const H: u32 = 720;
    let texture = |format, w, h| objects::texture(temporal::storage_texture(format, w, h)).ok_or("no texture");
    let (color, depth, motion, out) = (texture(70, W / 2, H / 2)?, texture(55, W / 2, H / 2)?, texture(115, W / 2, H / 2)?, texture(70, W, H)?);
    // Rings and slanted stripes; `x`, `y` in output pixels.
    let picture = |x: f32, y: f32| -> [u8; 4] {
        let rings = ((x - 640.0).hypot(y - 360.0) * 0.55).sin();
        let stripes = (x * 0.35 + y * 0.9).sin();
        [128.0 + 100.0 * rings, 128.0 + 100.0 * stripes, if (x as i32 / 40 + y as i32 / 40) % 2 == 0 { 60.0 } else { 200.0 }, 255.0].map(|v| v as u8)
    };
    let draw = |w: u32, h: u32, at: &dyn Fn(f32, f32) -> (f32, f32)| -> Vec<u8> {
        (0..w * h).flat_map(|i| { let (x, y) = at((i % w) as f32 + 0.5, (i / w) as f32 + 0.5); picture(x, y) }).collect()
    };
    let half = |v: f32| -> u16 { if v == 0.0 { 0 } else { let b = v.to_bits(); ((b >> 16 & 0x8000) + (((b >> 23 & 0xff) + 15 - 127) << 10) + (b >> 13 & 0x3ff)) as u16 } };
    let put = |t: &Texture, bytes: &[u8]| {
        let r = objects::Region { x: 0, y: 0, z: 0, w: t.width as u64, h: t.height as u64, d: 1 };
        super::encode::upload(g, t, r, 0, 0, bytes.as_ptr(), bytes.len() as u64 / t.height as u64, 0);
    };
    put(depth, &0.01f32.to_le_bytes().repeat((W * H / 4) as usize));
    let b = objects::make_buffer(g, (W * H * 4) as u64, 0x2, true);
    let read = || {
        let region = BufferImageCopy {
            image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_extent: Extent3D { width: W, height: H, depth: 1 },
            ..unsafe { std::mem::zeroed() }
        };
        super::encode::immediate(g, |cmd| call!(g.f, cmd_copy_image_to_buffer(cmd, out.image, 1, b.buf, 1, &region)));
        unsafe { std::slice::from_raw_parts(b.ptr, (W * H * 4) as usize) }
    };
    for (what, sign, speed) in [("still", 1.0, 0.0), ("still, jitter flipped", -1.0, 0.0), ("moving", 1.0, 3.0), ("moving, motion flipped", 1.0, -3.0)] {
        // The picture moves right by |speed| output pixels a frame; motion vectors: previous minus current, input pixels.
        put(motion, &[half(-speed / 2.0), 0, 0, 0].map(u16::to_le_bytes).concat().repeat((W * H / 4) as usize));
        for i in 0..32u32 {
            let shift = f32::abs(speed) * i as f32;
            let j = (temporal::halton(i + 1, 2) - 0.5, temporal::halton(i + 1, 3) - 0.5);
            // The viewport shift moves the picture by +j, so the sample at a pixel shows what lies at -j.
            put(color, &draw(W / 2, H / 2, &|x, y| ((x - j.0) * 2.0 - shift, (y - j.1) * 2.0)));
            let mut ok = false;
            super::encode::immediate(g, |cmd| ok = evaluate(g, cmd, color, &Inputs { depth, motion, jitter: (j.0 * sign, j.1 * sign), camera: CAMERA, reset: i == 0 }, out, i == 0));
            if !ok {
                return Err(format!("{what}: frame {i} failed"));
            }
        }
        let got = read();
        let want = draw(W, H, &|x, y| (x - f32::abs(speed) * 31.0, y));
        let error: f64 = got.iter().zip(&want).map(|(a, b)| (*a as f64 - *b as f64).powi(2)).sum::<f64>() / got.len() as f64;
        println!("{what}: {:.1} dB", 10.0 * (255.0f64.powi(2) / error).log10());
        if what == "still" {
            let rgb: Vec<u8> = got.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            std::fs::write(out_path, [format!("P6\n{W} {H}\n255\n").into_bytes(), rgb].concat()).map_err(|e| e.to_string())?;
        }
    }
    // A see-through net of thin green lines (a texture with holes) or a green pane that almost keeps its place on the
    // screen while the background slides past, as a hat on the player's head does. A pixel gets its motion and depth or
    // the background's by air2spv's rule (`makeCoverage`).
    put(depth, &0.001f32.to_le_bytes().repeat((W * H / 4) as usize));
    let net = |x: f32, y: f32, n: f32, wide: f32| -> f32 {
        let (x, y) = (x - 640.0 - 0.6 * n, y - 360.0 - 0.35 * n);
        // `wide` pixels, filtered over 1.5 (what the texture's smaller copies hold); 0: the pane.
        let line = |v: f32| ((wide + 1.5) / 3.0 - (v.rem_euclid(28.0) - 14.0).abs() / 1.5).clamp(0.0, (wide / 1.5).min(1.0));
        if x.hypot(y) > 150.0 { 0.0 } else if wide == 0.0 { 0.2 } else { line(x * 0.94 + y * 0.34).max(line(y * 0.94 - x * 0.34)) }
    };
    let ground = |x: f32, y: f32| [(120.0, 0.11, 0.05), (110.0, 0.07, -0.13), (100.0, 0.02, 0.16)].map(|(c, u, v)| c + 40.0 * (x * u + y * v).sin());
    let mix = |x: f32, y: f32, n: f32, wide: f32| -> (f32, [f32; 4]) {
        let (a, c) = (net(x, y, n, wide), ground(x + SLIDE * n, y));
        (a, [c[0] + (60.0 - c[0]) * a, c[1] + (255.0 - c[1]) * a, c[2] + (80.0 - c[2]) * a, 255.0])
    };
    const SLIDE: f32 = 4.0;
    for (what, wide, follow) in [("net with the background's motion", 2.4, false), ("net", 2.4, true), ("faint net", 0.4, true), ("faint pane", 0.0, true)] {
        for i in 0..32u32 {
            let j = (temporal::halton(i + 1, 2) - 0.5, temporal::halton(i + 1, 3) - 0.5);
            let (mut c, mut m, mut d) = (Vec::new(), Vec::new(), Vec::new());
            for p in 0..W * H / 4 {
                let at = |px: u32, py: u32| mix((px as f32 + 0.5 - j.0) * 2.0, (py as f32 + 0.5 - j.1) * 2.0, i as f32, wide);
                let (px, py) = (p % (W / 2), p / (W / 2));
                let (a, rgba) = at(px, py);
                let own = follow && (a >= 0.3 || a >= 0.05 && (at(px ^ 1, py).0 - a).abs() + (at(px, py ^ 1).0 - a).abs() >= 0.25 * a);
                c.extend(rgba.map(|v| v as u8));
                m.extend((if own { [half(-0.3), half(-0.175), 0, 0] } else { [half(SLIDE / 2.0), 0, 0, 0] }).map(u16::to_le_bytes).as_flattened());
                d.extend((if own { 0.01f32 } else { 0.001 }).to_le_bytes());
            }
            put(color, &c);
            put(motion, &m);
            put(depth, &d);
            let mut ok = false;
            super::encode::immediate(g, |cmd| ok = evaluate(g, cmd, color, &Inputs { depth, motion, jitter: j, camera: CAMERA, reset: i == 0 }, out, i == 0));
            if !ok {
                return Err(format!("{what}: frame {i} failed"));
            }
        }
        let got = read();
        let (mut error, mut n) = (0.0f64, 0u32);
        for p in 0..W * H {
            let (x, y) = ((p % W) as f32 + 0.5, (p / W) as f32 + 0.5);
            let (a, want) = mix(x, y, 31.0, wide);
            if (x - 658.6).hypot(y - 370.9) < 145.0 && a > 0.1 {
                error += (0..3).map(|c| (got[p as usize * 4 + c] as f64 - want[c] as f64).powi(2)).sum::<f64>();
                n += 3;
            }
        }
        println!("{what}: {:.1} dB", 10.0 * (255.0f64.powi(2) * n as f64 / error).log10());
    }
    // Its price per frame at 1920x1080 from half size (which also sets the upscaler up again for a new size).
    let (color, depth, motion, out) = (texture(70, 960, 540)?, texture(55, 960, 540)?, texture(115, 960, 540)?, texture(115, 1920, 1080)?);
    let run = |n: u32| {
        // One upscale per submission, as in a game: XeSS reuses its descriptor sets after a few frames.
        let (mut cpu, start) = (std::time::Duration::ZERO, std::time::Instant::now());
        for _ in 0..n {
            super::encode::immediate(g, |cmd| {
                let t = std::time::Instant::now();
                evaluate(g, cmd, color, &Inputs { depth, motion, jitter: (0.0, 0.0), camera: CAMERA, reset: false }, out, false);
                cpu += t.elapsed();
            });
        }
        ((start.elapsed() - cpu).as_secs_f64() * 1e3 / n as f64, cpu.as_secs_f64() * 1e3 / n as f64)
    };
    run(20);
    let (gpu_ms, cpu_ms) = run(200);
    println!("1920x1080 from 960x540: {gpu_ms:.2} ms a frame on the GPU, {cpu_ms:.3} ms on the CPU");
    Ok(())
}

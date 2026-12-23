//! AMD FSR 3.1 upscaling, on with `STARLIGHT_FSR3=1` (implies `STARLIGHT_TEMPORAL=1`; the launcher's upscaler choice
//! "fsr3"). Any GPU: AMD's shaders (FidelityFX SDK 1.1.4, MIT, unmodified in `fsr3/`) run as seven compute passes on
//! our command buffer. This module does what AMD's `ffx_fsr3upscaler.cpp` does around them: textures, constants, order.
//! Inputs are those of `dlss`, plus the camera matrix. Sharpening is left to our RCAS, like after DLSS.

use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture, texture};
use super::temporal::Inputs;
use super::vk::*;
use crate::objc::{Id, release};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub fn enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_FSR3").is_ok_and(|v| v == "1"))
}

/// The pipelines are built and work (until then FSR 1 upscales, without jitter).
pub fn available() -> bool {
    enabled() && PIPES.get().is_some_and(Option::is_some)
}

macro_rules! files { ($($f:literal),* $(,)?) => { &[$(($f, include_str!(concat!("fsr3/", $f)))),*] } }
/// AMD's headers, by the name `#include` ends with.
const HEADERS: &[(&str, &str)] = files![
    "ffx_core.h", "ffx_common_types.h", "ffx_core_glsl.h", "ffx_core_gpu_common.h", "ffx_core_gpu_common_half.h",
    "ffx_core_portability.h", "ffx_spd.h", "ffx_fsr3upscaler_callbacks_glsl.h", "ffx_fsr3upscaler_common.h",
    "ffx_fsr3upscaler_resources.h", "ffx_fsr3upscaler_sample.h", "ffx_fsr3upscaler_upsample.h",
    "ffx_fsr3upscaler_reproject.h", "ffx_fsr3upscaler_accumulate.h", "ffx_fsr3upscaler_prepare_inputs.h",
    "ffx_fsr3upscaler_luma_pyramid.h", "ffx_fsr3upscaler_shading_change_pyramid.h", "ffx_fsr3upscaler_shading_change.h",
    "ffx_fsr3upscaler_prepare_reactivity.h", "ffx_fsr3upscaler_luma_instability.h",
    // Frame generation (`fsr3gen`):
    "ffx_opticalflow_callbacks_glsl.h", "ffx_opticalflow_common.h", "ffx_opticalflow_resources.h", "ffx_opticalflow_prepare_luma.h",
    "ffx_opticalflow_compute_luminance_pyramid.h", "ffx_opticalflow_generate_scd_histogram.h", "ffx_opticalflow_compute_scd_divergence.h",
    "ffx_opticalflow_compute_optical_flow_v5.h", "ffx_opticalflow_filter_optical_flow_v5.h", "ffx_opticalflow_scale_optical_flow_advanced_v5.h",
    "ffx_frameinterpolation_callbacks_glsl.h", "ffx_frameinterpolation_common.h", "ffx_frameinterpolation_resources.h",
    "ffx_frameinterpolation_reconstruct_dilated_velocity_and_previous_depth.h", "ffx_frameinterpolation_setup.h",
    "ffx_frameinterpolation_reconstruct_previous_depth.h", "ffx_frameinterpolation_game_motion_vector_field.h",
    "ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid.h", "ffx_frameinterpolation_optical_flow_vector_field.h",
    "ffx_frameinterpolation_disocclusion_mask.h", "ffx_frameinterpolation.h", "ffx_frameinterpolation_compute_inpainting_pyramid.h",
    "ffx_frameinterpolation_inpainting.h",
];

/// AMD's build options (its CMake file and `getPipelinePermutationFlags`) for our inputs: LDR colour, unjittered
/// motion vectors at render size, reverse-Z. AMD uses a lookup table for the history filter only on its own GPUs.
const OPTIONS: &str = "
#define FFX_GPU 1
#define FFX_GLSL 1
#define FFX_SPD_NO_WAVE_OPERATIONS 1
#define FFX_FSR3UPSCALER_OPTION_UPSAMPLE_SAMPLERS_USE_DATA_HALF 0
#define FFX_FSR3UPSCALER_OPTION_ACCUMULATE_SAMPLERS_USE_DATA_HALF 0
#define FFX_FSR3UPSCALER_OPTION_REPROJECT_SAMPLERS_USE_DATA_HALF 1
#define FFX_FSR3UPSCALER_OPTION_UPSAMPLE_USE_LANCZOS_TYPE 2
#define FFX_FSR3UPSCALER_OPTION_REPROJECT_USE_LANCZOS_TYPE 0
#define FFX_FSR3UPSCALER_OPTION_HDR_COLOR_INPUT 0
#define FFX_FSR3UPSCALER_OPTION_LOW_RESOLUTION_MOTION_VECTORS 1
#define FFX_FSR3UPSCALER_OPTION_JITTERED_MOTION_VECTORS 0
#define FFX_FSR3UPSCALER_OPTION_INVERTED_DEPTH 1
#define FFX_FSR3UPSCALER_OPTION_APPLY_SHARPENING 0
";

/// Above every binding AMD's passes use.
const POINT: u32 = 30;
const LINEAR: u32 = 31;

/// One pass as a single GLSL file: includes inlined, `options` added (`half`: 16-bit maths where AMD uses it), and AMD's
/// text fitted to our bindings.
pub fn source(pass: &str, options: &str, half: bool) -> String {
    fn inline(text: &str, seen: &mut Vec<&'static str>, out: &mut String) {
        for line in text.lines() {
            let Some(path) = line.trim_start().strip_prefix("#include \"").and_then(|l| l.split('"').next()) else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            let name = path.rsplit('/').next().unwrap_or(path);
            // Not in the table: the CPU, HLSL and FSR 1 branches, which these options leave out.
            if let Some((name, text)) = HEADERS.iter().find(|h| h.0 == name) && !seen.contains(name) {
                seen.push(name);
                inline(text, seen, out);
            }
        }
    }
    let mut out = String::new();
    inline(pass, &mut Vec::new(), &mut out);
    // `ffx_fsr3upscaler.cpp` makes the luma history 16-bit float; the GLSL header still says rgba8.
    out.replacen("#version 450", &format!("#version 450{options}#define FFX_HALF {}\n", half as u32), 1)
        .replace("binding = 1000)", &format!("binding = {POINT})"))
        .replace("binding = 1001)", &format!("binding = {LINEAR})"))
        .replace("LUMA_HISTORY, rgba8)", "LUMA_HISTORY, rgba16f)")
        .replace("#define FSR3UPSCALER_BIND_SRV_LANCZOS_LUT ", "// no table: ")
}

#[derive(Clone, Copy)]
enum Size {
    Render,
    Half,
    /// Half with all its mip levels.
    Pyramid,
    Output,
    One,
}

/// Our textures (indices into `TEXTURES`). The first four pairs swap every frame: `Now` is written, `Prev` read.
const ACCUMULATION: usize = 0;
const LUMA: usize = 2;
const UPSCALED: usize = 4;
const HISTORY: usize = 6;
const DILATED_MOTION: usize = 8;
const DILATED_DEPTH: usize = 9;
const PREV_DEPTH: usize = 10;
/// Farthest depth, then luma instability (AMD's `IntermediateFp16x1`).
const SCRATCH: usize = 11;
const SHADING_CHANGE: usize = 12;
const NEW_LOCKS: usize = 13;
const MIPS: usize = 14;
const FARTHEST_MIP1: usize = 15;
const MASKS: usize = 16;
const COUNTER: usize = 17;
const FRAME_INFO: usize = 18;
/// Always 0: no reactive or composition mask, and exposure 1.
const ZERO: usize = 19;

/// (MTLPixelFormat, size)
const TEXTURES: [(u64, Size); 20] = [
    (10, Size::Render), (10, Size::Render),   // R8Unorm
    (25, Size::Render), (25, Size::Render),   // R16Float
    (115, Size::Output), (115, Size::Output), // RGBA16Float
    (115, Size::Render), (115, Size::Render),
    (65, Size::Render),  // RG16Float
    (55, Size::Render),  // R32Float
    (53, Size::Render),  // R32Uint
    (25, Size::Render),
    (10, Size::Half),
    (10, Size::Output),
    (65, Size::Pyramid),
    (25, Size::Half),
    (70, Size::Render),  // RGBA8Unorm
    (53, Size::One),
    (125, Size::One),    // RGBA32Float
    (10, Size::One),
];

#[derive(Clone, Copy)]
enum Bind {
    Color,
    Motion,
    Depth,
    Read(usize),
    Prev(usize),
    Now(usize),
    Write(usize),
    WriteNow(usize),
    Mip(usize),
    Target,
    Constants,
    Spd,
    /// Declared by AMD, left out by our options.
    Unused,
}
use Bind::*;
impl Bind {
    /// VkDescriptorType: sampled image, storage image or uniform buffer.
    fn descriptor(self) -> u32 {
        match self {
            Color | Motion | Depth | Read(_) | Prev(_) | Now(_) | Unused => 2,
            Write(_) | WriteNow(_) | Mip(_) | Target => 3,
            Constants | Spd => 6,
        }
    }
}

struct Pass {
    name: &'static str,
    source: &'static str,
    /// What the pass covers in 8×8 groups (`Pyramid`: AMD's downsampler, 64×64 groups over the render size).
    size: Size,
    /// By binding number.
    binds: &'static [Bind],
}

const PASSES: [Pass; 7] = [
    Pass { name: "inputs", source: include_str!("fsr3/ffx_fsr3upscaler_prepare_inputs_pass.glsl"), size: Size::Render,
           binds: &[Motion, Depth, Color, Write(DILATED_MOTION), Write(DILATED_DEPTH), Write(PREV_DEPTH), Write(SCRATCH), WriteNow(LUMA), Constants] },
    Pass { name: "luma-pyramid", source: include_str!("fsr3/ffx_fsr3upscaler_luma_pyramid_pass.glsl"), size: Size::Pyramid,
           binds: &[Now(LUMA), Read(SCRATCH), Write(COUNTER), Write(FRAME_INFO), Mip(0), Mip(1), Mip(2), Mip(3), Mip(4), Mip(5), Write(FARTHEST_MIP1), Constants, Spd] },
    Pass { name: "change-pyramid", source: include_str!("fsr3/ffx_fsr3upscaler_shading_change_pyramid_pass.glsl"), size: Size::Pyramid,
           binds: &[Now(LUMA), Prev(LUMA), Read(DILATED_MOTION), Read(ZERO), Write(COUNTER), Mip(0), Mip(1), Mip(2), Mip(3), Mip(4), Mip(5), Constants, Spd] },
    Pass { name: "change", source: include_str!("fsr3/ffx_fsr3upscaler_shading_change_pass.glsl"), size: Size::Half,
           binds: &[Read(MIPS), Write(SHADING_CHANGE), Constants] },
    Pass { name: "reactivity", source: include_str!("fsr3/ffx_fsr3upscaler_prepare_reactivity_pass.glsl"), size: Size::Render,
           binds: &[Read(PREV_DEPTH), Read(DILATED_MOTION), Read(DILATED_DEPTH), Read(ZERO), Read(ZERO), Prev(ACCUMULATION), Read(SHADING_CHANGE), Now(LUMA), Read(ZERO),
                    Write(MASKS), Write(NEW_LOCKS), WriteNow(ACCUMULATION), Constants] },
    Pass { name: "instability", source: include_str!("fsr3/ffx_fsr3upscaler_luma_instability_pass.glsl"), size: Size::Render,
           binds: &[Read(ZERO), Read(MASKS), Read(DILATED_MOTION), Read(FRAME_INFO), Prev(HISTORY), Read(FARTHEST_MIP1), Now(LUMA), WriteNow(HISTORY), Write(SCRATCH), Constants] },
    Pass { name: "accumulate", source: include_str!("fsr3/ffx_fsr3upscaler_accumulate_pass.glsl"), size: Size::Output,
           binds: &[Read(ZERO), Read(MASKS), Read(DILATED_MOTION), Prev(UPSCALED), Unused, Read(FARTHEST_MIP1), Now(LUMA), Read(SCRATCH), Color,
                    WriteNow(UPSCALED), Target, Write(NEW_LOCKS), Constants] },
];

struct Pipes {
    /// (pipeline, layout) per pass.
    passes: Vec<(u64, u64)>,
    samplers: [u64; 2],
    /// `Params`, then the downsampler's six numbers at 256.
    constants: u64,
}
static PIPES: OnceLock<Option<Pipes>> = OnceLock::new();

/// Compiles the passes off the render thread (AMD's shaders take most of a second the first time).
pub fn start() {
    if enabled() {
        std::thread::spawn(|| PIPES.get_or_init(|| build(gpu::gpu())).is_some());
    }
}

fn build(g: &Gpu) -> Option<Pipes> {
    let start = Instant::now();
    let constants = std::mem::ManuallyDrop::new(objects::make_buffer(g, 512, 0x10 | 0x2, false)).buf;
    let passes = PASSES.iter().map(|p| {
        let bindings = p.binds.iter().enumerate().filter(|b| !matches!(b.1, Unused)).map(|(i, b)| (i as u32, b.descriptor()));
        pipeline(g, &format!("fsr3-{}", p.name), &source(p.source, OPTIONS, g.half_float), bindings)
    }).collect::<Option<Vec<_>>>()?;
    eprintln!("starlight-rt: FSR 3.1: ready ({} ms)", start.elapsed().as_millis());
    Some(Pipes { passes, samplers: samplers(g), constants })
}

/// Clamping samplers: nearest and linear.
pub fn samplers(g: &Gpu) -> [u64; 2] {
    [0, 1].map(|filter| {
        let sci = SamplerCreateInfo { mag_filter: filter, min_filter: filter, mipmap_mode: filter, address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, max_lod: 1000.0, ..Default::default() };
        let mut s = 0;
        call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut s));
        s
    })
}

/// A compute pipeline and its layout from GLSL. `bindings`: (binding, VkDescriptorType); the two samplers are added.
/// Shaders with wave operations get subgroups of 32: AMD's count on 32 or 64, and Intel's compiler may pick fewer.
pub fn pipeline(g: &Gpu, name: &str, source: &str, bindings: impl Iterator<Item = (u32, u32)>) -> Option<(u64, u64)> {
    let binding = |binding: u32, descriptor_type: u32| DescriptorSetLayoutBinding { binding, descriptor_type, descriptor_count: 1, stage_flags: 0x20, ..Default::default() };
    let bindings: Vec<_> = bindings.chain([(POINT, 0), (LINEAR, 0)]).map(|(i, ty)| binding(i, ty)).collect();
    let ci = DescriptorSetLayoutCreateInfo { flags: 1, binding_count: bindings.len() as u32, p_bindings: bindings.as_ptr(), ..Default::default() };
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout))).ok()?;
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout))).ok()?;
    let words = super::shaders::glsl(name, "comp", source)?;
    let mci = ShaderModuleCreateInfo { code_size: words.len() * 4, p_code: words.as_ptr(), ..Default::default() };
    let mut m = 0;
    call!(g.f, create_shader_module(g.device, &mci, gpu::null(), &mut m));
    let waves = source.contains("#define FFX_WAVE 1");
    if waves && !g.subgroups_of_32 {
        eprintln!("starlight-rt: {name}: this GPU has no subgroups of 32");
        return None;
    }
    let (flags, p_next) = if waves { (gpu::FULL_SUBGROUPS, (&raw const gpu::SUBGROUPS_OF_32).cast()) } else { (0, gpu::null()) };
    let ci = ComputePipelineCreateInfo {
        stage: PipelineShaderStageCreateInfo { flags, p_next, stage: 0x20, module: m, p_name: c"main".as_ptr(), ..Default::default() },
        layout,
        ..Default::default()
    };
    let mut p = 0;
    let r = call!(g.f, create_compute_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut p));
    call!(g.f, destroy_shader_module(g.device, m, gpu::null()));
    gpu::check("vkCreateComputePipelines (fsr3)", r).ok()?;
    Some((p, layout))
}

/// What a pass has at one binding: (binding, VkDescriptorType, image view or buffer, offset in the buffer).
pub type Slot = (u32, u32, u64, u64);

/// Runs one pass and waits for it.
pub fn dispatch(g: &Gpu, cmd: usize, (pipeline, layout): (u64, u64), samplers: [u64; 2], slots: impl Iterator<Item = Slot>, groups: [u32; 3]) {
    const MAX: usize = 32; // the most push descriptors Vulkan promises
    let (mut images, mut buffers) = ([DescriptorImageInfo::default(); MAX], [DescriptorBufferInfo::default(); MAX]);
    let mut writes = [WriteDescriptorSet::default(); MAX];
    let mut n = 0;
    for (dst_binding, descriptor_type, handle, offset) in slots.chain([(POINT, 0, samplers[0], 0), (LINEAR, 0, samplers[1], 0)]) {
        match descriptor_type {
            0 => images[n].sampler = handle,
            2 | 3 => images[n] = DescriptorImageInfo { sampler: 0, image_view: handle, image_layout: 1 },
            _ => buffers[n] = DescriptorBufferInfo { buffer: handle, offset, range: if descriptor_type == 6 { 256 } else { !0 } },
        }
        writes[n] = WriteDescriptorSet { dst_binding, descriptor_count: 1, descriptor_type, ..Default::default() };
        n += 1;
    }
    for i in 0..n {
        (writes[i].p_image_info, writes[i].p_buffer_info) = (&images[i], &buffers[i]);
    }
    call!(g.f, cmd_bind_pipeline(cmd, 1, pipeline));
    call!(g.f, cmd_push_descriptor_set_khr(cmd, 1, layout, 0, n as u32, writes.as_ptr()));
    call!(g.f, cmd_dispatch(cmd, groups[0], groups[1], groups[2]));
    super::encode::global_barrier(g, cmd);
}

/// `cbFSR3UPSCALER_t` (std140; every member is 4 or 8 bytes wide and falls into place).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Params {
    render: [i32; 2],
    prev_render: [i32; 2],
    output: [i32; 2],
    prev_output: [i32; 2],
    max_render: [i32; 2],
    max_output: [i32; 2],
    device_to_view: [f32; 4],
    jitter: [f32; 2],
    prev_jitter: [f32; 2],
    motion_scale: [f32; 2],
    downscale: [f32; 2],
    motion_jitter: [f32; 2],
    tan_half_fov: f32,
    jitter_phases: f32,
    seconds: f32,
    delta_pre_exposure: f32,
    metres_per_unit: f32,
    frame: f32,
    velocity_factor: f32,
    reactiveness_scale: f32,
    shading_change_scale: f32,
    accumulation_per_frame: f32,
    min_disocclusion: f32,
}

struct State {
    size: (u32, u32, u32, u32),
    textures: Vec<Id>,
    /// Views of the pyramid's first six levels.
    mips: [u64; 6],
    /// Which half of the pairs is `Now`.
    now: usize,
    frame: u32,
    jitter: (f32, f32),
    last: Option<Instant>,
}
static STATE: Mutex<State> = Mutex::new(State { size: (0, 0, 0, 0), textures: Vec::new(), mips: [0; 6], now: 0, frame: 0, jitter: (0.0, 0.0), last: None });

pub fn clear(g: &Gpu, cmd: usize, t: &Texture, color: [f32; 4]) {
    let range = ImageSubresourceRange { aspect_mask: 1, base_mip_level: 0, level_count: !0, base_array_layer: 0, layer_count: !0 };
    let value = ClearColorValue { float32: color };
    call!(g.f, cmd_clear_color_image(cmd, t.image, 1, &value, 1, &range));
}

/// New textures for these sizes (zeroed on `cmd`). False if one could not be made.
fn resize(g: &Gpu, cmd: usize, st: &mut State, size: (u32, u32, u32, u32)) -> bool {
    st.size = (0, 0, 0, 0);
    for t in st.textures.drain(..) {
        release(t);
    }
    let old = std::mem::take(&mut st.mips);
    g.retire(move |g| old.iter().filter(|v| **v != 0).for_each(|v| call!(g.f, destroy_image_view(g.device, *v, gpu::null()))));
    for (format, s) in TEXTURES {
        let (w, h, mips) = match s {
            Size::Render => (size.0, size.1, 1),
            Size::Half => (size.0 / 2, size.1 / 2, 1),
            Size::Pyramid => (size.0 / 2, size.1 / 2, (size.0 / 2).max(size.1 / 2).ilog2() + 1),
            Size::Output => (size.2, size.3, 1),
            Size::One => (1, 1, 1),
        };
        let id = super::temporal::storage_mips(format, w, h, mips);
        let Some(t) = texture(id) else { return false };
        clear(g, cmd, t, [0.0; 4]);
        st.textures.push(id);
    }
    let Some(t) = texture(st.textures[MIPS]) else { return false };
    st.mips = std::array::from_fn(|i| objects::make_view(g, t, t.format, t.ty, (i as u32, 1), (0, 1)));
    st.size = size;
    true
}

/// AMD's `deviceToViewDepth` from Roblox's row-major view-projection matrix: view distance = `[1]` / (depth - `[0]`),
/// then the tangents of half the horizontal and vertical field of view.
pub fn device_to_view(m: &[f32; 16]) -> [f32; 4] {
    let dot = |a: usize, b: usize| (0..3).map(|i| m[a * 4 + i] * m[b * 4 + i]).sum::<f32>();
    let forward = dot(3, 3);
    let c = dot(2, 3) / forward;
    // The small offset keeps the sky (depth 0 of an infinite projection) finite, as AMD does.
    let v = [c - f32::EPSILON, m[11] - c * m[15], (forward / dot(0, 0)).sqrt(), (forward / dot(1, 1)).sqrt()];
    if v.iter().all(|x| x.is_finite()) && v[1] > 0.0 { v } else { [-f32::EPSILON, 0.1, 1.0, 1.0] }
}

/// Upscales `color` into `out` on `cmd` (outside any render pass). False if FSR 3.1 is not usable.
pub fn evaluate(g: &Gpu, cmd: usize, color: &Texture, t: &Inputs, out: &Texture, reset: bool) -> bool {
    let Some(pipes) = PIPES.get().and_then(Option::as_ref).filter(|_| enabled()) else { return false };
    let size = (color.width, color.height, out.width, out.height);
    // The pyramid needs six levels.
    if size.0.max(size.1) < 64 || (t.depth.width, t.depth.height) != (size.0, size.1) {
        return false;
    }
    let mut st = STATE.lock().unwrap();
    let fresh = st.size != size;
    if fresh {
        if !resize(g, cmd, &mut st, size) {
            return false;
        }
        eprintln!("starlight-rt: FSR 3.1: {}x{} -> {}x{} (texture LOD bias {:.2})", size.0, size.1, size.2, size.3, super::upscale::lod_bias());
    }
    let reset = reset || fresh;
    st.now ^= 1;
    st.frame = if reset { 0 } else { st.frame + 1 };
    let now = Instant::now();
    let seconds = st.last.replace(now).map_or(0.0, |l| (now - l).as_secs_f32().min(1.0));
    let (render, output) = ([size.0 as i32, size.1 as i32], [size.2 as i32, size.3 as i32]);
    let ratio = size.2 as f32 / size.0 as f32;
    let device_to_view = device_to_view(&t.camera);
    let params = Params {
        render, prev_render: render, max_render: render, output, prev_output: output, max_output: output,
        device_to_view,
        jitter: [t.jitter.0, t.jitter.1],
        prev_jitter: [st.jitter.0, st.jitter.1],
        motion_scale: [1.0 / size.0 as f32, 1.0 / size.1 as f32],
        downscale: [size.0 as f32 / size.2 as f32, size.1 as f32 / size.3 as f32],
        motion_jitter: [0.0; 2],
        tan_half_fov: device_to_view[2],
        jitter_phases: (8.0 * ratio * ratio).floor(),
        seconds,
        delta_pre_exposure: 1.0,
        metres_per_unit: 0.28, // a stud
        frame: st.frame as f32,
        velocity_factor: 1.0, reactiveness_scale: 1.0, shading_change_scale: 1.0,
        accumulation_per_frame: 1.0 / 3.0, min_disocclusion: -1.0 / 3.0,
    };
    st.jitter = t.jitter;
    let (gx, gy) = (size.0.div_ceil(64), size.1.div_ceil(64));
    let spd: [u32; 6] = [size.0.max(size.1).ilog2().min(12), gx * gy, 0, 0, size.0, size.1];

    let own = |i: usize| texture(st.textures[i]).unwrap();
    super::encode::global_barrier(g, cmd); // Roblox's scene writes and last frame's → ours
    call!(g.f, cmd_update_buffer(cmd, pipes.constants, 0, size_of::<Params>() as u64, (&raw const params).cast()));
    call!(g.f, cmd_update_buffer(cmd, pipes.constants, 256, size_of_val(&spd) as u64, spd.as_ptr().cast()));
    for i in [PREV_DEPTH, COUNTER, MIPS] {
        clear(g, cmd, own(i), [0.0; 4]);
    }
    if reset {
        clear(g, cmd, own(ACCUMULATION + (st.now ^ 1)), [0.0; 4]);
        clear(g, cmd, own(FRAME_INFO), [-1.0, 1.0, 0.0, 0.0]);
    }
    super::encode::global_barrier(g, cmd);

    for (pass, &pipe) in PASSES.iter().zip(&pipes.passes) {
        let slots = pass.binds.iter().enumerate().filter(|b| !matches!(b.1, Unused)).map(|(i, b)| {
            let (handle, offset) = match *b {
                Color => (color.view, 0),
                Motion => (t.motion.view, 0),
                Depth => (t.depth.view, 0),
                Target => (out.view, 0),
                Read(i) | Write(i) => (own(i).view, 0),
                Now(i) | WriteNow(i) => (own(i + st.now).view, 0),
                Prev(i) => (own(i + (st.now ^ 1)).view, 0),
                Mip(i) => (st.mips[i], 0),
                Constants | Unused => (pipes.constants, 0),
                Spd => (pipes.constants, 256),
            };
            (i as u32, b.descriptor(), handle, offset)
        });
        let (x, y) = match pass.size {
            Size::Render | Size::One => (size.0.div_ceil(8), size.1.div_ceil(8)),
            Size::Half => ((size.0 / 2).div_ceil(8), (size.1 / 2).div_ceil(8)),
            Size::Pyramid => (gx, gy),
            Size::Output => (size.2.div_ceil(8), size.3.div_ceil(8)),
        };
        dispatch(g, cmd, pipe, pipes.samplers, slots, [x, y, 1]);
    }
    true
}

/// `--fsr3`: `upscale::selftest` for FSR 3.1.
pub fn selftest(out: &str) -> Result<(), String> {
    super::upscale::selftest(out, c"STARLIGHT_FSR3", &|g| PIPES.get_or_init(|| build(g)).is_some(), &evaluate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_distance_from_the_camera_matrix() {
        // Roblox's scene matrix from a 0.751 frame (reverse-Z, near 0.1, infinite), as in `temporal`'s test.
        let m = [0.803, 0.0, 0.0, 0.0, 0.0, 1.379, -0.37, 0.655, 0.0, 0.0, 0.0, 0.1, 0.0, -0.259, -0.966, 35.153];
        let v = device_to_view(&m);
        let distance = |depth: f32| v[1] / (depth - v[0]);
        assert!((distance(0.1 / 50.0) - 50.0).abs() < 0.1, "{v:?}");
        assert!(distance(0.0) > 1e5 && distance(0.0).is_finite());
        assert!((v[2] - 1.0 / 0.803).abs() < 0.01 && (v[2] / v[3] - 1.778).abs() < 0.01, "{v:?}");
        // A finite reverse-Z projection: near 1, far 101.
        let m = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.01, 1.01, 0.0, 0.0, -1.0, 0.0];
        let v = device_to_view(&m);
        assert!((v[1] / (1.0 - v[0]) - 1.0).abs() < 1e-3 && (v[1] / (0.0 - v[0]) - 101.0).abs() < 0.1, "{v:?}");
    }

    #[test]
    fn sources_are_whole() {
        assert_eq!(size_of::<Params>(), 148);
        for p in &PASSES {
            let s = source(p.source, OPTIONS, true);
            // Every binding the shader declares is one we list, and nothing we rewrite was missed.
            let declared = s.lines().filter(|l| l.starts_with("#define FSR3UPSCALER_BIND_")).filter_map(|l| l.split_whitespace().nth(2)?.parse::<usize>().ok()).max();
            assert_eq!(declared, Some(p.binds.len() - 1), "{}", p.name);
            assert!(!s.contains("binding = 100") && !s.contains("LUMA_HISTORY, rgba8"), "{}", p.name);
        }
    }
}

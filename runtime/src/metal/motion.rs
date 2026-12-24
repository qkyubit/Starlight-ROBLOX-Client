//! Motion vectors of moving objects (characters, vehicles, tools). `temporal::motion` knows only the camera's motion,
//! so without this an upscaler looks for a moving object's past in the wrong place: it ghosts and never gets smooth.
//!
//! Roblox places objects in three buffers (slot 1: a draw's bones, instances or bone numbers; 9: all instances;
//! 10: bones). air2spv writes a motion variant of every vertex shader that reads them: it computes the position twice,
//! from this frame's buffers and from the same slots with last frame's contents, and drops triangles that did not
//! move. After the scene's geometry its depth-writing draws are repeated with those variants into the motion vector
//! image, wherever the scene depth says the object is the visible surface.
//!
//! See-through surfaces (glass, fences, textures with holes) come later in the frame and write no depth, so the depth
//! and motion under them are the background's. They are repeated just before the upscaler runs, with Roblox's fragment
//! shader reduced to its opacity: where that is at least 30 %, or less in fine detail (air2spv's `makeCoverage`), the
//! surface's own motion and depth replace those.
//!
//! Roblox also gives an object's number to another one, and then "last frame's place" is somewhere else entirely. So a
//! far jump counts only if what was at that place last frame moved the same way (`TRUST`); otherwise the object keeps the
//! camera's motion. Upscalers hide such a wrong vector, FSR 3 frame generation showed it as a patch of another place.
//!
//! Then the object buffers are copied for the next frame. Roblox's buffers are only read. `STARLIGHT_OBJECT_MOTION=0`
//! turns this off.

use super::encode::{BufBind, global_barrier};
use super::gpu::{self, Gpu, call};
use super::objects::{self, Buffer, Texture};
use super::vk::*;
use crate::objc::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, mpsc};

/// A temporal upscaler is switched on (it may still be loading) and the GPU has cull distances.
pub fn wanted() -> bool {
    static W: OnceLock<bool> = OnceLock::new();
    *W.get_or_init(|| {
        let set = |k: &str| std::env::var(k).unwrap_or_default();
        (super::dlss::enabled() || super::xess::enabled() || super::fsr3::enabled() || matches!(set("STARLIGHT_TEMPORAL").as_str(), "1" | "mv"))
            && set("STARLIGHT_OBJECT_MOTION") != "0"
            && gpu::gpu().cull_distance
    })
}

/// The Metal buffer slots the variants read: Roblox's `Globals`, the three above, and the bone numbers of a cluster's parts.
pub const SLOTS: [usize; 5] = [0, 1, 9, 10, 11];
/// Variants read last frame's slot n at binding 192 + n.
const LAST: u32 = 192;
/// The scene depth and last frame's motion vectors, for the fragment shader.
const DEPTH: u32 = 96;
const PAST: u32 = 97;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bind {
    binding: u32,
    /// Index into `SLOTS`.
    slot: usize,
    last: bool,
    uniform: bool,
    size: u64,
}
impl Bind {
    /// From air2spv's index: `u1:3456` (uniform) or `r201:112` (storage).
    fn parse(note: &str) -> Option<Bind> {
        let (n, size) = note.get(1..)?.split_once(':')?;
        let binding: u32 = n.parse().ok()?;
        let slot = SLOTS.iter().position(|&s| s as u32 == binding % LAST)?;
        Some(Bind { binding, slot, last: binding >= LAST, uniform: note.starts_with('u'), size: size.parse().ok()? })
    }
}

/// A variant of one of Roblox's shaders.
pub struct Shader {
    spirv: Vec<u32>,
    id: u64,
    /// A vertex shader's buffers.
    binds: Vec<Bind>,
    /// A fragment shader's resources: (binding, VkDescriptorType).
    fragment: Vec<(u32, u32)>,
}
impl Shader {
    pub fn new<'a>(spirv: Vec<u32>, fragment: bool, notes: impl Iterator<Item = &'a str>) -> Option<Shader> {
        let id = spirv.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &w| (h ^ w as u64).wrapping_mul(0x100_0000_01b3));
        let mut shader = Shader { spirv, id, binds: Vec::new(), fragment: Vec::new() };
        if fragment {
            shader.fragment = notes.map(|n| objects::binding_of(n.split(':').next()?, b'f')).collect::<Option<_>>()?;
        } else {
            shader.binds = notes.map(Bind::parse).collect::<Option<_>>()?;
        }
        Some(shader)
    }
    /// Per-draw bones of a mesh that instances share: only the instance number tells two characters' draws apart.
    pub fn needs_instance(&self) -> bool {
        self.binds.iter().any(|b| b.last && b.uniform) && self.binds.iter().any(|b| b.slot == 2)
    }
}

pub struct Pipeline {
    pipeline: u64,
    layout: u64,
    binds: Vec<Bind>,
    /// Descriptors of the fragment shader (see-through surfaces): (binding, VkDescriptorType).
    pub fragment: Vec<(u32, u32)>,
    see_through: bool,
    /// Reads per-draw constants of last frame, found by the draw's key.
    keyed: bool,
}
/// Filled in by the builder thread (Some(None): failed).
pub type Slot = OnceLock<Option<Pipeline>>;

type Job = (Arc<Shader>, Option<Arc<Shader>>, Vec<VertexInputAttributeDescription>, Vec<VertexInputBindingDescription>, u32, Arc<Slot>);

/// The motion pipeline for a vertex shader and vertex layout, built in the background; shared by every Roblox pipeline
/// that differs only in how it colours the surface. `fragment`: the opacity shader of a see-through surface.
pub fn pipeline(shader: &Arc<Shader>, fragment: Option<&Arc<Shader>>, attrs: &[VertexInputAttributeDescription], vbinds: &[VertexInputBindingDescription], topology: u32) -> Arc<Slot> {
    static MADE: Mutex<Option<HashMap<Vec<u32>, Arc<Slot>>>> = Mutex::new(None);
    static BUILDER: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    let f = fragment.map_or(0, |f| f.id);
    let mut key = vec![shader.id as u32, (shader.id >> 32) as u32, f as u32, (f >> 32) as u32, topology];
    key.extend(attrs.iter().flat_map(|a| [a.location, a.binding, a.format, a.offset]));
    key.extend(vbinds.iter().flat_map(|b| [b.binding, b.stride, b.input_rate]));
    MADE.lock().unwrap().get_or_insert_default().entry(key).or_insert_with(|| {
        let slot = Arc::new(Slot::new());
        let builder = BUILDER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::spawn(move || {
                for (shader, fragment, attrs, vbinds, topology, slot) in rx {
                    let p = build(gpu::gpu(), &shader, fragment.as_deref(), &attrs, &vbinds, topology);
                    if let Err(e) = &p {
                        eprintln!("starlight-rt: object motion: {e}");
                    }
                    let _ = slot.set(p.ok());
                }
            });
            Mutex::new(tx)
        });
        let _ = builder.lock().unwrap().send((shader.clone(), fragment.cloned(), attrs.to_vec(), vbinds.to_vec(), topology, slot.clone()));
        slot
    }).clone()
}

/// Is this the object's own past? `moved`: its way back to last frame's place, `own`: that without the camera's part (pixels).
/// Motion vector images keep `own` in their last two channels.
/// ponytail: a row of equal objects whose numbers all shift by one, frame after frame, still passes for motion.
const TRUST: &str = "
bool trusted(vec2 px, vec2 moved, vec2 own) {
    const float NEAR = 4.0; // a wrong vector this short does not show; a tool in first person hardly moves on the screen
    if (min(length(moved), length(own)) < NEAR) return true;
    const ivec2 AROUND[5] = ivec2[](ivec2(0), ivec2(2, 0), ivec2(-2, 0), ivec2(0, 2), ivec2(0, -2)); // thin things
    for (int i = 0; i < 5; i++) {
        ivec2 at = ivec2(floor(px + moved)) + AROUND[i];
        if (all(greaterThanEqual(at, ivec2(0))) && all(lessThan(at, textureSize(past, 0))) && distance(texelFetch(past, at, 0).ba, own) < 0.5 * length(own)) return true;
    }
    return false;
}
";

const FRAGMENT: &str = "#version 450
layout(location=0) in vec4 now;
layout(location=1) in vec4 last; // where it was, seen by this frame's camera
layout(location=0) out vec4 mv;
layout(push_constant) uniform P { mat4 reproj; vec2 size; float show; } p; // see temporal.rs
layout(set=0, binding=96) uniform sampler2D depth;
layout(set=0, binding=97) uniform sampler2D past;
TRUST
void main() {
    float d = texelFetch(depth, ivec2(gl_FragCoord.xy), 0).r;
    vec4 q = p.reproj * last, c = p.reproj * now;
    // Another surface is visible here (in front of this one, or behind a hole in its texture).
    if (abs(gl_FragCoord.z - d) > d * 2e-3 + 1e-7 || q.w <= 0.0) discard;
    vec2 m = (q.xy / q.w - now.xy / now.w) * vec2(0.5, -0.5) * p.size, own = (q.xy / q.w - c.xy / c.w) * vec2(0.5, -0.5) * p.size;
    mv = p.show > 0.5 ? vec4(1.0, clamp(0.06 + m.x * 0.05, 0.0, 0.3), clamp(0.06 + m.y * 0.05, 0.0, 0.3), 1.0) : vec4(trusted(gl_FragCoord.xy, m, own) ? m : m - own, own);
}
";

fn build(g: &Gpu, shader: &Shader, see_through: Option<&Shader>, attrs: &[VertexInputAttributeDescription], vbinds: &[VertexInputBindingDescription], topology: u32) -> Result<Pipeline, String> {
    static FS: OnceLock<Option<Vec<u32>>> = OnceLock::new();
    let fs = match see_through {
        Some(f) => &f.spirv,
        None => FS.get_or_init(|| super::shaders::glsl("object-motion", "frag", &FRAGMENT.replace("TRUST", TRUST))).as_ref().ok_or("no fragment shader")?,
    };
    let mut bindings: Vec<_> = shader.binds.iter().map(|b| DescriptorSetLayoutBinding {
        binding: b.binding, descriptor_type: if b.uniform { 6 } else { 7 }, descriptor_count: 1, stage_flags: 1, ..Default::default()
    }).collect();
    let fragment = see_through.map_or(vec![(DEPTH, 1), (PAST, 1)], |f| f.fragment.clone());
    bindings.extend(fragment.iter().map(|&(binding, descriptor_type)| DescriptorSetLayoutBinding { binding, descriptor_type, descriptor_count: 1, stage_flags: 0x10, ..Default::default() }));
    if bindings.len() > MAX_BINDS {
        return Err(format!("{} bindings", bindings.len()));
    }
    let ci = DescriptorSetLayoutCreateInfo { flags: 1, binding_count: bindings.len() as u32, p_bindings: bindings.as_ptr(), ..Default::default() };
    let mut set_layout = 0;
    gpu::check("vkCreateDescriptorSetLayout", call!(g.f, create_descriptor_set_layout(g.device, &ci, gpu::null(), &mut set_layout)))?;
    let range = PushConstantRange { stage_flags: 0x10, offset: 0, size: 76 };
    let pci = PipelineLayoutCreateInfo { set_layout_count: 1, p_set_layouts: &set_layout, push_constant_range_count: 1, p_push_constant_ranges: &range, ..Default::default() };
    let mut layout = 0;
    gpu::check("vkCreatePipelineLayout", call!(g.f, create_pipeline_layout(g.device, &pci, gpu::null(), &mut layout)))?;
    let (vm, fm) = (super::pipeline::module(g, &shader.spirv), super::pipeline::module(g, fs));
    let stages = [(1, vm, c"main0"), (0x10, fm, if see_through.is_some() { c"main0" } else { c"main" })]
        .map(|(stage, module, name)| PipelineShaderStageCreateInfo { stage, module, p_name: name.as_ptr(), ..Default::default() });
    let vi = PipelineVertexInputStateCreateInfo {
        vertex_binding_description_count: vbinds.len() as u32,
        p_vertex_binding_descriptions: vbinds.as_ptr(),
        vertex_attribute_description_count: attrs.len() as u32,
        p_vertex_attribute_descriptions: attrs.as_ptr(),
        ..Default::default()
    };
    let ia = PipelineInputAssemblyStateCreateInfo { topology, ..Default::default() };
    let vp = PipelineViewportStateCreateInfo { viewport_count: 1, scissor_count: 1, ..Default::default() };
    let rs = PipelineRasterizationStateCreateInfo { line_width: 1.0, ..Default::default() };
    let ms = PipelineMultisampleStateCreateInfo { rasterization_samples: 1, ..Default::default() };
    let ds = PipelineDepthStencilStateCreateInfo::default();
    let blend = PipelineColorBlendAttachmentState { color_write_mask: 0xf, ..Default::default() };
    let cb = PipelineColorBlendStateCreateInfo { attachment_count: 1, p_attachments: &blend, ..Default::default() };
    let dynamic = [0u32, 1, 1000267000, 1000267001, 1000267002]; // viewport, scissor, cull mode, front face, topology
    let dy = PipelineDynamicStateCreateInfo { dynamic_state_count: dynamic.len() as u32, p_dynamic_states: dynamic.as_ptr(), ..Default::default() };
    let format = if see_through.is_some() { 109u32 } else { 97 }; // R32G32B32A32_SFLOAT, R16G16B16A16_SFLOAT
    let rendering = PipelineRenderingCreateInfo { color_attachment_count: 1, p_color_attachment_formats: &format, ..Default::default() };
    let ci = GraphicsPipelineCreateInfo {
        p_next: gpu::void(&rendering), stage_count: 2, p_stages: stages.as_ptr(), p_vertex_input_state: &vi, p_input_assembly_state: &ia, p_viewport_state: &vp,
        p_rasterization_state: &rs, p_multisample_state: &ms, p_depth_stencil_state: &ds, p_color_blend_state: &cb, p_dynamic_state: &dy, layout, ..Default::default()
    };
    let mut pipeline = 0;
    let r = call!(g.f, create_graphics_pipelines(g.device, 0, 1, &ci, gpu::null(), &mut pipeline));
    for m in [vm, fm] {
        call!(g.f, destroy_shader_module(g.device, m, gpu::null()));
    }
    gpu::check("vkCreateGraphicsPipelines", r)?;
    Ok(Pipeline { pipeline, layout, binds: shader.binds.clone(), fragment, see_through: see_through.is_some(), keyed: shader.binds.iter().any(|b| b.last && b.uniform) })
}

/// A draw of the scene's geometry, kept until the motion vectors are built.
pub struct Draw {
    pub pipeline: Arc<Slot>,
    /// Buffers in `SLOTS`.
    pub bufs: [BufBind; 5],
    /// Vertex buffers (binding, buffer, offset); buffer 0: unused.
    pub vertex: [(u32, u64, u64); 4],
    /// Index buffer (buffer, offset, type).
    pub index: Option<(u64, u64, u32)>,
    /// Vertices or indices, instances, first vertex, base vertex, base instance.
    pub args: [u32; 5],
    pub topology: u32,
    pub viewport: Viewport,
    pub scissor: Rect2D,
    pub cull: u32,
    pub front: u32,
    /// The first instance's number, if `Shader::needs_instance`.
    pub instance: u32,
    /// What Roblox's fragment shader reads, in the order of `Pipeline::fragment` (see-through surfaces only).
    pub fragment: Vec<Resource>,
}
#[derive(Clone, Copy)]
pub enum Resource {
    Buffer(BufBind),
    Image(u64),
    Sampler(u64),
}
impl Draw {
    /// The same mesh drawn again in the next frame has the same key (its constants are at a new address every frame).
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (self.vertex[0], self.index, self.args[0], self.args[2], self.args[3], self.instance).hash(&mut h);
        h.finish()
    }
}

/// Last frame's contents of a buffer all draws share.
struct Shared {
    slot: usize,
    from: (u64, u64),
    copy: Buffer,
}
#[derive(Default)]
struct State {
    draws: Vec<Draw>,
    /// Last frame's per-draw constants, and where each draw's are: (key, slot) → offset.
    constants: Option<Buffer>,
    offsets: HashMap<(u64, usize), u64>,
    shared: Vec<Shared>,
    /// The frame `draws` are from.
    recorded: u64,
    /// The command buffer they were last recorded in.
    cmd: usize,
    /// The frame `offsets` and `shared` are from.
    frame: u64,
    sampler: u64,
    /// The see-through surfaces' last place and depth (RGBA32Float), and the pass that merges them.
    layer: Id,
    merge: Option<Option<(u64, u64)>>,
    stats: Stats,
}
#[derive(Default)]
struct Stats {
    since: Option<std::time::Instant>,
    frames: u32,
    draws: usize,
    see_through: usize,
    repeated: usize,
    unknown: usize,
    late: usize,
    left: usize,
    between: usize,
    elsewhere: usize,
    bytes: u64,
    time: std::time::Duration,
}
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// A geometry pass ended.
pub fn add(cmd: usize, draws: &mut Vec<Draw>) {
    if !draws.is_empty() {
        let mut guard = STATE.lock().unwrap();
        let st = guard.get_or_insert_default();
        if std::mem::replace(&mut st.recorded, super::temporal::frame()) != st.recorded {
            st.draws.clear(); // of a frame that was not upscaled
        }
        st.cmd = cmd;
        st.draws.append(draws);
    }
}

/// The most descriptors one draw may push (the limit Vulkan guarantees).
const MAX_BINDS: usize = 32;

/// Larger shared buffers are not copied every frame (their objects keep the camera's motion).
const SHARED_MAX: u64 = 64 << 20;

/// What `temporal` knows about the frame.
pub struct Frame<'a> {
    pub number: u64,
    /// Last frame's clip space from this frame's (column-major); None without a last frame.
    pub reproj: Option<&'a [f32; 16]>,
    pub motion: &'a Texture,
    /// Last frame's.
    pub past: &'a Texture,
    /// The single-sample copy of the scene depth.
    pub depth: &'a Texture,
    pub jitter: (f32, f32),
    /// Debug: show the motion as colours, moving objects in red.
    pub show: bool,
}

/// This frame's draws. A frame that is not upscaled leaves its own behind, and `add` clears them only when the next one has any:
/// drawn again after their buffers were freed, they can hang the GPU.
fn take_draws(st: &mut State, frame: u64, cmd: usize) -> Vec<Draw> {
    if st.recorded != frame {
        st.stats.left += st.draws.len();
        st.draws.clear();
    }
    if st.cmd != cmd {
        st.stats.elsewhere += st.draws.len();
    }
    std::mem::take(&mut st.draws)
}

/// The pipelines that are built, with each draw's key.
fn ready(draws: &[Draw]) -> Vec<(&Draw, &Pipeline, u64)> {
    let mut seen: HashMap<u64, u64> = HashMap::new();
    draws.iter().filter_map(|d| {
        let p = d.pipeline.get()?.as_ref()?;
        let key = if p.keyed {
            let key = d.key();
            let n = seen.entry(key).or_default();
            *n += 1;
            key.wrapping_add(*n)
        } else {
            0
        };
        Some((d, p, key))
    }).collect()
}

/// After the scene's solid geometry (outside rendering, the camera's motion is written): its moving objects.
pub fn solid(g: &Gpu, cmd: usize, f: &Frame) {
    let mut guard = STATE.lock().unwrap();
    let Some(st) = guard.as_mut() else { return };
    let start = std::time::Instant::now();
    super::gpu::marks::step(g, cmd, super::gpu::marks::GAME, || "motion vectors of solid objects".into());
    let draws = take_draws(st, f.number, cmd);
    if st.frame.wrapping_add(1) != f.number {
        st.offsets.clear();
        st.shared.clear();
    }
    if let Some(reproj) = f.reproj {
        let mut pc = [0f32; 19];
        pc[..16].copy_from_slice(reproj);
        pc[16..].copy_from_slice(&[f.motion.width as f32, f.motion.height as f32, f.show as u32 as f32]);
        // See-through surfaces between the solid ones wait for `finish`: their pipelines take other descriptors, and drawn
        // with these they read constants that are not there, which hangs the GPU.
        let (later, solid): (Vec<_>, Vec<_>) = ready(&draws).into_iter().partition(|d| d.1.see_through);
        st.stats.between += later.len();
        repeat(g, cmd, st, &solid, f.motion, Some((&pc, [f.depth, f.past])));
    }
    st.draws = draws; // `finish` keeps their buffers
    st.stats.time += start.elapsed();
}

/// Before the upscaler: the see-through surfaces, then copies of the object buffers for the next frame.
pub fn finish(g: &Gpu, cmd: usize, f: &Frame) {
    let mut guard = STATE.lock().unwrap();
    let Some(st) = guard.as_mut() else { return };
    let start = std::time::Instant::now();
    super::gpu::marks::step(g, cmd, super::gpu::marks::GAME, || "motion vectors of see-through objects".into());
    let mut draws = take_draws(st, f.number, cmd);
    let all = ready(&draws);
    let see_through: Vec<_> = all.iter().filter(|d| d.1.see_through).copied().collect();
    if let Some(reproj) = f.reproj && !see_through.is_empty() {
        see_through_layer(g, cmd, st, &see_through, reproj, f);
    }
    keep(g, cmd, st, &all);
    global_barrier(g, cmd);
    st.frame = f.number;
    let (count, see_through) = (all.len(), see_through.len());
    drop(all);
    draws.clear();
    st.draws = draws; // keeps the allocation
    if objects::debug() {
        let s = &mut st.stats;
        s.frames += 1;
        s.draws += count;
        s.see_through += see_through;
        s.time += start.elapsed();
        let since = *s.since.get_or_insert(start);
        if since.elapsed().as_secs() >= 5 {
            let n = s.frames as usize;
            eprintln!("starlight-rt: object motion: {} draws a frame ({} see-through), {} repeated, {} new or changed, {} KiB kept, {:.0} us; {} skipped in all, their pipeline came late; {} of frames that were not upscaled dropped, {} see-through ones between solid ones, {} from another command buffer",
                s.draws / n, s.see_through / n, s.repeated / n, s.unknown / n, s.bytes / 1024 / n as u64, s.time.as_secs_f64() * 1e6 / n as f64, s.late, s.left, s.between, s.elsewhere);
            *s = Stats::default();
        }
    }
}

const MERGE: &str = "#version 450
layout(local_size_x=8, local_size_y=8) in;
layout(push_constant) uniform P { mat4 reproj; vec2 size; vec2 jitter; float show; } p; // see temporal.rs
layout(set=0, binding=0, rgba32f) uniform readonly image2D layer; // last frame's place (seen by this camera), depth now
layout(set=0, binding=1, rgba16f) uniform writeonly image2D mv;
layout(set=0, binding=2, r32f) uniform image2D depth;
layout(set=0, binding=3) uniform sampler2D past;
TRUST
void main() {
    ivec2 px = ivec2(gl_GlobalInvocationID.xy);
    if (px.x >= int(p.size.x) || px.y >= int(p.size.y)) return;
    vec4 s = imageLoad(layer, px);
    if (s.w <= 0.0 || s.w < imageLoad(depth, px).r * 0.998) return; // nothing, or behind something solid
    vec4 q = p.reproj * vec4(s.xyz, 1.0);
    if (q.w <= 0.0) return;
    vec2 uv = (vec2(px) + 0.5 - p.jitter) / p.size;
    vec4 c = p.reproj * vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, s.w, 1.0);
    vec2 m = (q.xy / q.w * vec2(0.5, -0.5) + 0.5 - uv) * p.size, own = (q.xy / q.w - c.xy / c.w) * vec2(0.5, -0.5) * p.size;
    imageStore(depth, px, vec4(s.w));
    imageStore(mv, px, p.show > 0.5 ? vec4(1.0, clamp(0.06 + m.x * 0.05, 0.0, 0.3), 1.0, 1.0) : vec4(trusted(vec2(px) + 0.5, m, own) ? m : m - own, own));
}
";

/// Draws the see-through surfaces' place and depth into a layer of their own (Roblox draws them back to front, so the
/// nearest stays), then takes them over where nothing solid is in front.
fn see_through_layer(g: &Gpu, cmd: usize, st: &mut State, draws: &[(&Draw, &Pipeline, u64)], reproj: &[f32; 16], f: &Frame) -> Option<()> {
    let (w, h) = (f.motion.width, f.motion.height);
    if objects::texture(st.layer).is_none_or(|t| t.width != w || t.height != h) {
        if st.layer != 0 {
            release(st.layer);
        }
        st.layer = super::temporal::drawn_texture(125, w, h); // RGBA32Float
    }
    let layer = objects::texture(st.layer)?;
    let (pipe, layout) = (*st.merge.get_or_insert_with(|| super::temporal::compute(g, "see-through", &MERGE.replace("TRUST", TRUST), &[3, 3, 3, 1], 84)))?;
    repeat(g, cmd, st, draws, layer, None);
    global_barrier(g, cmd);
    let mut pc = [0f32; 21];
    pc[..16].copy_from_slice(reproj);
    pc[16..].copy_from_slice(&[w as f32, h as f32, f.jitter.0, f.jitter.1, f.show as u32 as f32]);
    let images = [layer, f.motion, f.depth, f.past].map(|t| DescriptorImageInfo { sampler: st.sampler, image_view: t.view, image_layout: 1 });
    let writes: [_; 4] = std::array::from_fn(|i| WriteDescriptorSet { dst_binding: i as u32, descriptor_count: 1, descriptor_type: if i == 3 { 1 } else { 3 }, p_image_info: &images[i], ..Default::default() });
    call!(g.f, cmd_bind_pipeline(cmd, 1, pipe));
    call!(g.f, cmd_push_descriptor_set_khr(cmd, 1, layout, 0, 4, writes.as_ptr()));
    call!(g.f, cmd_push_constants(cmd, layout, 0x20, 0, 84, pc.as_ptr().cast()));
    call!(g.f, cmd_dispatch(cmd, w.div_ceil(8), h.div_ceil(8), 1));
    Some(())
}

/// Draws objects again with their motion pipelines. `solid`: push constants, the scene depth and last frame's motion, over what `target`
/// holds; None: see-through surfaces, into a cleared `target`, those that did not move included (what is behind them,
/// at another distance, moves differently with the camera).
fn repeat(g: &Gpu, cmd: usize, st: &mut State, draws: &[(&Draw, &Pipeline, u64)], target: &Texture, solid: Option<(&[f32; 19], [&Texture; 2])>) {
    if st.sampler == 0 {
        call!(g.f, create_sampler(g.device, &SamplerCreateInfo { address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, ..Default::default() }, gpu::null(), &mut st.sampler));
    }
    let attachment = RenderingAttachmentInfo { image_view: target.view, image_layout: 1, load_op: solid.is_none() as u32, ..Default::default() };
    let ri = RenderingInfo {
        render_area: Rect2D { offset: Offset2D { x: 0, y: 0 }, extent: Extent2D { width: target.width, height: target.height } },
        layer_count: 1, color_attachment_count: 1, p_color_attachments: &attachment, ..Default::default()
    };
    global_barrier(g, cmd);
    call!(g.f, cmd_begin_rendering(cmd, &ri));
    let read = solid.map(|s| s.1.map(|t| DescriptorImageInfo { sampler: st.sampler, image_view: t.view, image_layout: 1 })).unwrap_or_default();
    let mut bound = 0;
    for (d, p, key) in draws {
        // Reserved, so the writes can point into them.
        let mut infos = [DescriptorBufferInfo::default(); MAX_BINDS];
        let mut images = [DescriptorImageInfo::default(); MAX_BINDS];
        let mut writes = [WriteDescriptorSet::default(); MAX_BINDS];
        // The builder thread finished the pipeline after the draw was recorded: what its fragment shader reads is not
        // known. Drawn with descriptors that are not set, it hung the GPU (Xid 109, Pressure, 2026-12-22).
        let late = solid.is_none() && d.fragment.len() != p.fragment.len();
        st.stats.late += late as usize;
        let (mut found, mut missing) = (false, late);
        for (i, b) in p.binds.iter().enumerate() {
            let now = d.bufs[b.slot];
            infos[i] = DescriptorBufferInfo { buffer: now.buf, offset: now.offset, range: if b.uniform { now.size.min(65536) } else { now.size } };
            missing |= now.buf == 0;
            // Not found (new object, reordered draws): this frame's, which means "did not move by itself".
            if b.last && b.uniform {
                if let (Some(c), Some(&offset)) = (&st.constants, st.offsets.get(&(*key, b.slot))) {
                    infos[i] = DescriptorBufferInfo { buffer: c.buf, offset, range: b.size };
                    found = true;
                }
            } else if b.last {
                let of_slot = || st.shared.iter().filter(|s| s.slot == b.slot);
                let s = of_slot().find(|s| s.from == (now.buf, now.offset)).or_else(|| of_slot().next().filter(|_| of_slot().count() == 1));
                if let Some(s) = s {
                    infos[i] = DescriptorBufferInfo { buffer: s.copy.buf, offset: 0, range: s.copy.size };
                    found = true;
                }
            }
            writes[i] = WriteDescriptorSet { dst_binding: b.binding, descriptor_count: 1, descriptor_type: if b.uniform { 6 } else { 7 }, p_buffer_info: &infos[i], ..Default::default() };
        }
        let mut n = p.binds.len();
        for (binding, image) in [DEPTH, PAST].into_iter().zip(&read).filter(|_| solid.is_some()) {
            writes[n] = WriteDescriptorSet { dst_binding: binding, descriptor_count: 1, descriptor_type: 1, p_image_info: image, ..Default::default() };
            n += 1;
        }
        for (&(binding, ty), r) in p.fragment.iter().zip(&d.fragment) {
            match *r {
                Resource::Buffer(b) => {
                    infos[n] = DescriptorBufferInfo { buffer: b.buf, offset: b.offset, range: if ty == 6 { b.size.min(65536) } else { b.size } };
                    missing |= b.buf == 0;
                }
                Resource::Image(view) => {
                    images[n] = DescriptorImageInfo { sampler: 0, image_view: view, image_layout: 1 };
                    missing |= view == 0;
                }
                Resource::Sampler(sampler) => {
                    images[n].sampler = sampler;
                    missing |= sampler == 0;
                }
            }
            writes[n] = WriteDescriptorSet { dst_binding: binding, descriptor_count: 1, descriptor_type: ty, p_buffer_info: &infos[n], p_image_info: &images[n], ..Default::default() };
            n += 1;
        }
        st.stats.unknown += !found as usize;
        if missing || !found && solid.is_some() {
            continue;
        }
        st.stats.repeated += 1;
        if bound != p.pipeline {
            bound = p.pipeline;
            call!(g.f, cmd_bind_pipeline(cmd, 0, p.pipeline));
            if let Some((pc, _)) = solid {
                call!(g.f, cmd_push_constants(cmd, p.layout, 0x10, 0, 76, pc.as_ptr().cast()));
            }
        }
        call!(g.f, cmd_push_descriptor_set_khr(cmd, 0, p.layout, 0, n as u32, writes.as_ptr()));
        for (binding, buf, offset) in d.vertex.iter().filter(|v| v.1 != 0) {
            call!(g.f, cmd_bind_vertex_buffers(cmd, *binding, 1, buf, offset));
        }
        call!(g.f, cmd_set_viewport(cmd, 0, 1, &d.viewport));
        call!(g.f, cmd_set_scissor(cmd, 0, 1, &d.scissor));
        call!(g.f, cmd_set_cull_mode(cmd, d.cull));
        call!(g.f, cmd_set_front_face(cmd, d.front));
        call!(g.f, cmd_set_primitive_topology(cmd, d.topology));
        let [count, instances, first, base_vertex, base_instance] = d.args;
        if let Some((buf, offset, ty)) = d.index {
            call!(g.f, cmd_bind_index_buffer(cmd, buf, offset, ty));
            call!(g.f, cmd_draw_indexed(cmd, count, instances, 0, base_vertex as i32, base_instance));
        } else {
            call!(g.f, cmd_draw(cmd, count, instances, first, base_instance));
        }
    }
    call!(g.f, cmd_end_rendering(cmd));
}

/// Copies the draws' object data for the next frame (after `repeat` read the last frame's copies).
fn keep(g: &Gpu, cmd: usize, st: &mut State, draws: &[(&Draw, &Pipeline, u64)]) {
    st.offsets.clear();
    let mut placed: HashMap<(u64, u64), u64> = HashMap::new();
    let mut copies: HashMap<u64, Vec<BufferCopy>> = HashMap::new();
    let mut shared: Vec<(usize, BufBind)> = Vec::new();
    let mut used = 0;
    for (d, p, key) in draws {
        for b in p.binds.iter().filter(|b| b.last) {
            let from = d.bufs[b.slot];
            if from.buf == 0 {
                continue;
            }
            if !b.uniform {
                if !shared.iter().any(|s| s.0 == b.slot && s.1 == from) && from.size <= SHARED_MAX {
                    shared.push((b.slot, from));
                }
                continue;
            }
            let offset = *placed.entry((from.buf, from.offset)).or_insert_with(|| {
                copies.entry(from.buf).or_default().push(BufferCopy { src_offset: from.offset, dst_offset: used, size: b.size.min(from.size) });
                used += b.size.next_multiple_of(256);
                used - b.size.next_multiple_of(256)
            });
            st.offsets.insert((*key, b.slot), offset);
        }
    }
    global_barrier(g, cmd);
    if used > 0 {
        // A replaced buffer lives on until the GPU is done with it (`Drop for Buffer`).
        let constants = match st.constants.take().filter(|c| c.size >= used) {
            Some(c) => c,
            None => objects::make_buffer(g, (used * 2).max(1 << 20), 0x2 | 0x10, false),
        };
        for (from, regions) in &copies {
            call!(g.f, cmd_copy_buffer(cmd, *from, constants.buf, regions.len() as u32, regions.as_ptr()));
        }
        st.constants = Some(constants);
    }
    let mut old = std::mem::take(&mut st.shared);
    for (slot, from) in shared {
        let copy = match old.iter().position(|s| s.slot == slot && s.copy.size == from.size) {
            Some(i) => old.swap_remove(i).copy,
            None => objects::make_buffer(g, from.size, 0x2 | 0x20, false),
        };
        call!(g.f, cmd_copy_buffer(cmd, from.buf, copy.buf, 1, &BufferCopy { src_offset: from.offset, dst_offset: 0, size: from.size }));
        used += from.size;
        st.shared.push(Shared { slot, from: (from.buf, from.offset), copy });
    }
    st.stats.bytes += used;
}

/// `--motion`: draws two squares with each kind of Roblox's object shaders, through the Metal calls Roblox makes. The
/// camera moves; one square moves along with it (its true motion is none), the other stays (its motion is the
/// camera's). Then the same with see-through squares in front of a solid wall. Then both with the squares' data trading
/// places (Roblox reuses an object's number for another), and with a square that really is fast. Prints the squares'
/// motion vectors in pixels and fails if one is wrong.
pub fn selftest() -> Result<(), String> {
    use super::objects::{bag, new_of};
    macro_rules! send { ($o:expr, $s:literal $(, $a:expr => $t:ty)*) => {{
        let f: extern "C" fn(Id, Sel $(, $t)*) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f($o, sel($s) $(, $a)*)
    }} }
    super::headless(&[c"STARLIGHT_TEMPORAL"]);
    super::install();
    let g = gpu::gpu();
    const W: u32 = 640;
    const H: u32 = 360;
    /// The depth of a wall 20 studs away, behind everything.
    const WALL: f64 = 0.1 / 20.0;
    let device = super::device();
    let texture = |format: u64, usage: u64, w: u32, h: u32| {
        let d = new_of("MTLTextureDescriptor");
        for (k, v) in [("pixelFormat", format), ("width", w as u64), ("height", h as u64), ("usage", usage), ("storageMode", 2)] {
            bag(d).vals.insert(k.into(), v);
        }
        send!(device, "newTextureWithDescriptor:", d => Id)
    };
    let buffer = |bytes: &[u8]| {
        let b = send!(device, "newBufferWithLength:options:", bytes.len() as u64 => u64, 0 => u64);
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), objects::buffer(b).unwrap().ptr, bytes.len()) };
        b
    };
    let bytes = |v: &[f32]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
    let (color, depth, post) = (texture(70, 5, W, H), texture(252, 5, W, H), texture(70, 5, 64, 64));
    super::upscale::seen(color, W * 2, H * 2);
    let queue = send!(device, "newCommandQueue");

    // Two triangles, one stud to each side. A vertex: position, a zero uint4 (normals, colours, bone numbers), bone weights.
    let mut mesh = Vec::new();
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        mesh.extend(bytes(&[x, y, 0.0, 1.0]));
        mesh.extend([0u32, 0, 0, 0, 255, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
    }
    let (mesh, numbers) = (buffer(&mesh), buffer(&[0u32, 1].map(u32::to_le_bytes).concat()));
    let mut fs = super::shaders::glsl("motion-test", "frag", "#version 450\nlayout(location=0) out vec4 c; void main() { c = vec4(1.0); }\n").ok_or("no fragment shader")?;
    let at = fs.windows(2).position(|w| w == [0x6e69_616d, 0]).ok_or("no entry point")?;
    fs[at + 1] = '0' as u32; // "main" → "main0", as air2spv names it
    let fragment = new_of("StarlightMTLFunction");
    set_state(fragment, objects::Function { spirv: Arc::new(fs.clone()), stage: b'f', bindings: Vec::new(), hash: 0 });
    // Two of Roblox's for see-through surfaces: one always opaque, one whose opacity is the object's (varying 2)
    // times a fade by distance (varying 4, off here).
    // Their colours do not matter here.
    let roblox = |inputs: &[u32]| {
        let hash = super::shaders::find_variant(b'a', |notes, hash| {
            let locations = |s: &Shader| s.spirv.windows(4).filter(|w| w[0] == 4 << 16 | 71 && w[2] == 30).map(|w| w[3]).collect::<std::collections::BTreeSet<_>>();
            notes.iter().all(|n| *n == "u0:992") && super::shaders::variant(b'a', hash).is_some_and(|s| locations(&s).iter().eq(inputs))
        })?.hash;
        let f = new_of("StarlightMTLFunction");
        set_state(f, objects::Function { spirv: Arc::new(fs.clone()), stage: b'f', bindings: Vec::new(), hash });
        Some(f)
    };
    let (opaque, tinted) = (roblox(&[0, 14, 15]).ok_or("no opaque fragment shader")?, roblox(&[0, 2, 4, 14, 15]).ok_or("no tinted fragment shader")?);

    // A place: a 3×4 matrix that only shifts; an instance: place, scale, colour, the rest zero (112 bytes).
    let place = |x: f32| [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -10.0];
    let tint = |x: f32, opacity: f32| -> Vec<f32> { [&place(x)[..], &[1.0; 4], &[opacity; 4], &[0.0; 8]].concat() };
    let instance = |x: f32| tint(x, 1.0);
    let origin = || -> Vec<f32> { let mut p = instance(0.0); p[11] = 0.0; p };
    let padded = |mut v: Vec<f32>, size: usize| -> Vec<u8> { v.resize(size / 4, 0.0); bytes(&v) };
    /// (Metal slot, contents for both squares at once or for each square) of one kind, from the squares' x.
    type Data = Vec<(u64, Vec<Vec<u8>>)>;
    type Kind<'a> = (&'a str, u64, &'a dyn Fn([f32; 2]) -> Data);
    let kinds: [Kind; 5] = [
        ("instances", 9, &|x| vec![(9, vec![padded([instance(x[0]), tint(x[1], 0.1)].concat(), 224)])]),
        ("instances with bones in constants", 10, &|x| vec![
            (9, vec![padded([origin(), origin()].concat(), 224)]), (10, x.map(|x| padded(place(x).to_vec(), 3456)).to_vec())]),
        ("instances with bones in a buffer", 48, &|x| vec![
            (9, vec![padded([origin(), origin()].concat(), 224)]), (10, vec![padded([place(x[0]), place(x[1])].concat(), 96)]),
            (1, [0u32, 1].map(|n| { let mut v = vec![0; 1152]; v[..4].copy_from_slice(&n.to_le_bytes()); v }).to_vec())]),
        ("instances in constants", 8176, &|x| vec![(1, x.map(|x| padded(instance(x), 8176)).to_vec())]),
        ("clusters", 3456, &|x| vec![(1, x.map(|x| padded(place(x).to_vec(), 3456)).to_vec()), (11, vec![vec![0; 8192]])]),
    ];
    let mut bad = 0;
    #[derive(Clone, Copy, PartialEq)]
    enum Scene { Plain, Traded, Fast }
    let scenes = [Scene::Plain, Scene::Traded, Scene::Fast].into_iter().flat_map(|scene| [(scene, false), (scene, true)]);
    for ((scene, see_through), (kind, which, data)) in scenes.flat_map(|s| kinds.map(|k| (s, k))) {
        let fragment = if !see_through { fragment } else if which == 9 { tinted } else { opaque };
        let vertex = super::shaders::find_variant(b'm', |notes, _| match which {
            9 => notes == ["u0:992", "r9:112", "r201:112"],
            10 => notes.contains(&"u202:3456") && notes.contains(&"r9:112"),
            48 => notes.contains(&"r202:48"),
            8176 => notes == ["u0:992", "u1:8176", "u193:8176"],
            _ => notes == ["u0:992", "u1:3456", "u11:8192", "u193:3456"],
        }).ok_or_else(|| format!("{kind}: no such shader in the cache"))?;
        let f = new_of("StarlightMTLFunction");
        set_state(f, vertex);
        let pd = new_of("MTLRenderPipelineDescriptor");
        let vd = new_of("MTLVertexDescriptor");
        let (attributes, layouts) = (send!(vd, "attributes"), send!(vd, "layouts"));
        for location in 0..13u64 {
            let (format, buffer, offset) = match location { 0 => (31, 30, 0), 12 => (36, 29, 0), 10 => (39, 30, 32), _ => (39, 30, 16) };
            let a = send!(attributes, "objectAtIndexedSubscript:", location => u64);
            for (k, v) in [("format", format), ("bufferIndex", buffer), ("offset", offset)] {
                bag(a).vals.insert(k.into(), v);
            }
        }
        for (i, stride, step) in [(30u64, 48, 1), (29, 4, 2)] {
            let l = send!(layouts, "objectAtIndexedSubscript:", i => u64);
            for (k, v) in [("stride", stride), ("stepFunction", step), ("stepRate", 1)] {
                bag(l).vals.insert(k.into(), v);
            }
        }
        bag(pd).objs.extend([("vertexFunction".into(), f), ("fragmentFunction".into(), fragment), ("vertexDescriptor".into(), vd)]);
        bag(pd).vals.insert("depthAttachmentPixelFormat".into(), 252);
        bag(send!(send!(pd, "colorAttachments"), "objectAtIndexedSubscript:", 0 => u64)).vals.extend([("pixelFormat".into(), 70), ("blendingEnabled".into(), see_through as u64)]);
        let pipeline = send!(device, "newRenderPipelineStateWithDescriptor:error:", pd => Id, 0 => usize);
        let p = state::<super::pipeline::RenderPipeline>(pipeline).ok_or("no pipeline")?;
        let motion = if see_through { &p.see_through } else { &p.motion }.clone().ok_or("no motion pipeline")?;
        let ds = new_of("MTLDepthStencilDescriptor");
        bag(ds).vals.extend([("depthCompareFunction".into(), 6), ("depthWriteEnabled".into(), !see_through as u64)]);
        let ds = send!(device, "newDepthStencilStateWithDescriptor:", ds => Id);

        // The squares start at x = -2 (moves with the camera) and x = 2 (stays, or flies against it); 0.2 studs a frame.
        for frame in 0..3 {
            super::layer::FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let shift = frame as f32 * 0.2;
            let mut globals = vec![0.8, 0.0, 0.0, -0.8 * shift, 0.0, 1.42, 0.0, 0.0, 0.0, 0.0, 0.0, 0.1, 0.0, 0.0, -1.0, 0.0];
            globals.resize(248, 0.0);
            let globals = buffer(&bytes(&globals));
            let slots: Vec<(u64, Vec<Id>)> = data(match scene {
                Scene::Traded if frame == 2 => [2.0, shift - 2.0],
                Scene::Fast => [shift - 2.0, 2.4 - 3.0 * shift],
                _ => [shift - 2.0, 2.0],
            }).iter().map(|(slot, v)| (*slot, v.iter().map(|b| buffer(b)).collect())).collect();
            let cmd = send!(queue, "commandBuffer");
            let pass = |color: Id, depth: Id, load: u64| {
                let rp = new_of("MTLRenderPassDescriptor");
                let a = send!(send!(rp, "colorAttachments"), "objectAtIndexedSubscript:", 0 => u64);
                bag(a).objs.insert("texture".into(), retain(color));
                bag(a).vals.insert("loadAction".into(), load);
                if depth != 0 {
                    let a = send!(rp, "depthAttachment");
                    bag(a).objs.insert("texture".into(), retain(depth));
                    bag(a).vals.extend([("loadAction".into(), load), ("clearDepth".into(), WALL.to_bits())]);
                }
                send!(cmd, "renderCommandEncoderWithDescriptor:", rp => Id)
            };
            if see_through {
                // Roblox's order: solid geometry, something else (the motion vectors are built), see-through geometry.
                let e = pass(color, depth, 2);
                send!(e, "setVertexBuffer:offset:atIndex:", globals => Id, 0 => u64, 0 => u64); // the camera
                send!(e, "endEncoding");
                send!(pass(post, 0, 2), "endEncoding");
            }
            let e = pass(color, depth, if see_through { 1 } else { 2 });
            send!(e, "setRenderPipelineState:", pipeline => Id);
            send!(e, "setDepthStencilState:", ds => Id);
            send!(e, "setVertexBuffer:offset:atIndex:", mesh => Id, 0 => u64, 30 => u64);
            send!(e, "setVertexBuffer:offset:atIndex:", numbers => Id, 0 => u64, 29 => u64);
            send!(e, "setVertexBuffer:offset:atIndex:", globals => Id, 0 => u64, 0 => u64);
            send!(e, "setFragmentBuffer:offset:atIndex:", globals => Id, 0 => u64, 0 => u64);
            for square in 0..2usize {
                for (slot, buffers) in &slots {
                    send!(e, "setVertexBuffer:offset:atIndex:", buffers[square.min(buffers.len() - 1)] => Id, 0 => u64, *slot => u64);
                }
                // Instances in constants are numbered from the draw's first.
                let first = if which == 8176 || which == 3456 { 0 } else { square as u64 };
                send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:", 3 => u64, 0 => u64, 6 => u64, 1 => u64, first => u64);
            }
            send!(e, "endEncoding");
            send!(pass(post, 0, 2), "endEncoding");
            send!(cmd, "commit");
            send!(cmd, "waitUntilCompleted");
            // Only now: the first frame's draws are recorded without their motion pipeline, which is there when they are
            // repeated (it froze the GPU in games; STARLIGHT_VK_VALIDATE=1 shows descriptors that are not set).
            let start = std::time::Instant::now();
            while motion.get().is_none() && start.elapsed().as_secs() < 20 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            super::encode::immediate(g, |cmd| super::temporal::finish(g, cmd));
        }
        let mv = super::temporal::inputs().ok_or("no motion vectors")?.motion;
        let out = objects::make_buffer(g, (W * H * 8) as u64, 0x2, true);
        let region = BufferImageCopy {
            image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_extent: Extent3D { width: W, height: H, depth: 1 },
            ..unsafe { std::mem::zeroed() }
        };
        super::encode::immediate(g, |cmd| call!(g.f, cmd_copy_image_to_buffer(cmd, mv.image, 1, out.buf, 1, &region)));
        // Half float (these values are normal numbers or zero).
        let half = |at: usize| -> f32 {
            let h = unsafe { *out.ptr.cast::<u16>().add(at) } as u32;
            if h & 0x7fff == 0 { 0.0 } else { f32::from_bits((h & 0x8000) << 16 | (((h >> 10 & 31) + 112) << 23) | (h & 0x3ff) << 13) }
        };
        // Seen by the last camera (at 0.4): 0.8 / 10 of half the width per stud.
        let expected = 0.2 * 0.8 / 10.0 * W as f32 / 2.0;
        let kind = format!("{}{kind}", if see_through { "see-through " } else { "" });
        // The wall is twice as far away as the squares.
        let faint = ("almost invisible, so the wall's", expected / 2.0);
        let (one, other, at) = match scene {
            Scene::Plain => (("moves with the camera", 0.0), ("stays", expected), 1.6),
            // What it did is unknown, so the camera's motion.
            Scene::Traded => (("now has the other's number", expected), ("now has the other's number", expected), 1.6),
            Scene::Fast => (("moves with the camera", 0.0), ("is fast", expected * 4.0), 0.8),
        };
        let (one, other) = match see_through && which == 9 {
            true if scene == Scene::Traded => (faint, other),
            true => (one, faint),
            false => (one, other),
        };
        for ((what, want), x) in [(one, -2.0), (other, at), (("the wall", expected / 2.0), -0.6)] {
            let px = ((x * 0.08 + 1.0) * 0.5 * W as f32) as usize;
            let i = ((H / 2) as usize * W as usize + px) * 4;
            let (mx, my) = (half(i), half(i + 1));
            let ok = (mx - want).abs() < 0.05 && my.abs() < 0.05;
            bad += !ok as u32;
            println!("{kind}: {what}: motion {mx:.2}, {my:.2} px (expected {want:.2}, 0) {}", if ok { "ok" } else { "WRONG" });
        }
        // The next frame has the objects but is not upscaled (no `finish`), then their buffers go. In the frame after it nothing is
        // drawn: the old draws must not come back (with STARLIGHT_VK_VALIDATE=1, buffers that are gone show).
        let camera = buffer(&bytes(&[&[0.8f32, 0.0, 0.0, 0.0, 0.0, 1.42, 0.0, 0.0, 0.0, 0.0, 0.0, 0.1, 0.0, 0.0, -1.0, 0.0][..], &[0.0; 232]].concat()));
        for drawn in [true, false] {
            super::layer::FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let slots: Vec<(u64, Vec<Id>)> = data([-2.0, 2.0]).iter().map(|(slot, v)| (*slot, v.iter().map(|b| buffer(b)).collect())).collect();
            let cmd = send!(queue, "commandBuffer");
            for (color, depth) in [(color, depth), (post, 0)] {
                let rp = new_of("MTLRenderPassDescriptor");
                let a = send!(send!(rp, "colorAttachments"), "objectAtIndexedSubscript:", 0 => u64);
                bag(a).objs.insert("texture".into(), retain(color));
                bag(a).vals.insert("loadAction".into(), 2);
                if depth != 0 {
                    let a = send!(rp, "depthAttachment");
                    bag(a).objs.insert("texture".into(), retain(depth));
                    bag(a).vals.extend([("loadAction".into(), 2), ("clearDepth".into(), WALL.to_bits())]);
                }
                let e = send!(cmd, "renderCommandEncoderWithDescriptor:", rp => Id);
                if depth != 0 {
                    send!(e, "setVertexBuffer:offset:atIndex:", camera => Id, 0 => u64, 0 => u64);
                }
                if depth != 0 && drawn {
                    send!(e, "setRenderPipelineState:", pipeline => Id);
                    send!(e, "setDepthStencilState:", ds => Id);
                    send!(e, "setVertexBuffer:offset:atIndex:", mesh => Id, 0 => u64, 30 => u64);
                    send!(e, "setVertexBuffer:offset:atIndex:", numbers => Id, 0 => u64, 29 => u64);
                    send!(e, "setFragmentBuffer:offset:atIndex:", camera => Id, 0 => u64, 0 => u64);
                    for (slot, buffers) in &slots {
                        send!(e, "setVertexBuffer:offset:atIndex:", buffers[0] => Id, 0 => u64, *slot => u64);
                    }
                    send!(e, "drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:", 3 => u64, 0 => u64, 6 => u64, 1 => u64, 0 => u64);
                }
                send!(e, "endEncoding");
            }
            send!(cmd, "commit");
            send!(cmd, "waitUntilCompleted");
            slots.into_iter().flat_map(|s| s.1).for_each(|b| release(b));
        }
        let old = STATE.lock().unwrap().as_ref().map_or(0, |s| s.draws.len());
        bad += (old > 0) as u32;
        println!("{kind}: {old} draws of an earlier frame came back {}", if old == 0 { "ok" } else { "WRONG" });
    }
    if bad > 0 { Err(format!("{bad} motion vectors are wrong")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_notes() {
        assert_eq!(Bind::parse("u193:3456"), Some(Bind { binding: 193, slot: 1, last: true, uniform: true, size: 3456 }));
        assert_eq!(Bind::parse("r9:112"), Some(Bind { binding: 9, slot: 2, last: false, uniform: false, size: 112 }));
        assert_eq!(Bind::parse("u5:16"), None); // a slot we do not keep
        assert_eq!(Shader::new(vec![1], true, ["u0:992", "t3", "s3"].into_iter()).unwrap().fragment, [(96, 6), (131, 2), (163, 0)]);
        let shader = |notes: &[&str]| Shader::new(vec![1], false, notes.iter().copied()).unwrap().needs_instance();
        assert!(shader(&["u0:992", "r9:112", "u10:3456", "r201:112", "u202:3456"]));
        assert!(!shader(&["u0:992", "r9:112", "r201:112"]));
        assert!(!shader(&["u0:992", "u1:3456", "u193:3456"]));
    }
}

//! FSR 3 frame generation, on with `STARLIGHT_FRAMEGEN=fsr3`: the other maker of `framegen`'s pictures, for any GPU. AMD's shaders
//! (FidelityFX SDK 1.1.4, MIT, unmodified in `fsr3/`) run as compute passes on our command buffer: optical flow finds
//! how the picture itself moved (shadows, reflections, moving textures), then frame interpolation mixes that with the
//! game's motion vectors. This module does what AMD's `ffx_opticalflow.cpp` and `ffx_frameinterpolation.cpp` do around them.

use super::dlss::Frames;
use super::fsr3::{clear, device_to_view, dispatch, pipeline, samplers, source};
use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture, texture};
use super::vk::*;
use crate::objc::{Id, release};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// AMD's build options (its CMake files and `getPipelinePermutationFlags`) for our inputs: LDR colour, unjittered
/// motion vectors at render size, reverse-Z.
const OPTIONS: &str = "
#define FFX_GPU 1
#define FFX_GLSL 1
#define FFX_SPD_NO_WAVE_OPERATIONS 1
#define FFX_OPTICALFLOW_OPTION_HDR_COLOR_INPUT 0
#define FFX_FRAMEINTERPOLATION_OPTION_UPSAMPLE_SAMPLERS_USE_DATA_HALF 0
#define FFX_FRAMEINTERPOLATION_OPTION_ACCUMULATE_SAMPLERS_USE_DATA_HALF 0
#define FFX_FRAMEINTERPOLATION_OPTION_REPROJECT_SAMPLERS_USE_DATA_HALF 1
#define FFX_FRAMEINTERPOLATION_OPTION_POSTPROCESSLOCKSTATUS_SAMPLERS_USE_DATA_HALF 0
#define FFX_FRAMEINTERPOLATION_OPTION_UPSAMPLE_USE_LANCZOS_TYPE 2
#define FFX_FRAMEINTERPOLATION_OPTION_LOW_RES_MOTION_VECTORS 1
#define FFX_FRAMEINTERPOLATION_OPTION_JITTER_MOTION_VECTORS 0
#define FFX_FRAMEINTERPOLATION_OPTION_INVERTED_DEPTH 1
";

/// (name, AMD's file, what each binding is: `s`ampled image, storage `i`mage, `u`niform buffer, the counters' storage
/// `b`uffer, `-` nothing)
type Pass = (&'static str, &'static str, &'static str);
macro_rules! pass { ($name:literal, $file:literal, $binds:literal) => { ($name, include_str!(concat!("fsr3/ffx_", $file, ".glsl")), $binds) } }
const PASSES: [Pass; 17] = [
    pass!("luma", "opticalflow_prepare_luma_pass", "siu"),
    pass!("luma-pyramid", "opticalflow_compute_luminance_pyramid_pass", "iiiiiiiuu"),
    pass!("histogram", "opticalflow_generate_scd_histogram_pass", "siu"),
    pass!("divergence", "opticalflow_compute_scd_divergence_pass", "iiiiu"),
    pass!("search", "opticalflow_compute_optical_flow_advanced_pass_v5", "ssiiu"),
    pass!("filter", "opticalflow_filter_optical_flow_pass_v5", "siu"),
    pass!("scale", "opticalflow_scale_optical_flow_advanced_pass_v5", "sssiiu"),
    pass!("dilate", "frameinterpolation_reconstruct_and_dilate_pass", "ssiiiu"),
    pass!("setup", "frameinterpolation_setup_pass", "siiiiibu"),
    pass!("depth", "frameinterpolation_reconstruct_previous_depth_pass", "ssssiu"),
    pass!("game-field", "frameinterpolation_game_motion_vector_field_pass", "sssssiiu"),
    pass!("field-pyramid", "frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass", "ssbiiiiiiiiiiiiiuu"),
    pass!("flow-field", "frameinterpolation_optical_flow_vector_field_pass", "sssss-iiu"),
    pass!("disocclusion", "frameinterpolation_disocclusion_mask_pass", "sssssssiu"),
    pass!("interpolate", "frameinterpolation_pass", "ssssssssbiu"),
    pass!("colour-pyramid", "frameinterpolation_compute_inpainting_pyramid_pass", "sbiiiiiiiiiiiiiuu"),
    pass!("inpaint", "frameinterpolation_inpainting_pass", "ssss---iu"),
];
const PREPARE_LUMA: usize = 0;
const LUMA_PYRAMID: usize = 1;
const SCENE_HISTOGRAM: usize = 2;
const DIVERGENCE: usize = 3;
const SEARCH: usize = 4;
const FILTER: usize = 5;
const SCALE: usize = 6;
const DILATE: usize = 7;
const SETUP: usize = 8;
const RECONSTRUCT_DEPTH: usize = 9;
const GAME_FIELD: usize = 10;
const FIELD_PYRAMID: usize = 11;
const FLOW_FIELD: usize = 12;
const DISOCCLUSION: usize = 13;
const INTERPOLATE: usize = 14;
const COLOUR_PYRAMID: usize = 15;
const INPAINT: usize = 16;

/// Where AMD's interpolation decides between the game's motion and the optical flow it compares the two frames by the ratio of
/// their brightness, so black against nearly black (grain, an upscaler's flicker) is as different as can be, and dark places
/// showed whatever bright thing a wrong flow pointed at. Colours this close (5 to 15 of 255) match.
const GAME_MATCH: (&str, &str) = (
    "FfxFloat32 fGame_Sim = NormalizedDot3(fPrevColorGame.fRaw, fCurrColorGame.fRaw);",
    "FfxFloat32x3 fApart = abs(fPrevColorGame.fRaw - fCurrColorGame.fRaw);
        FfxFloat32 fGame_Sim = ffxMax(NormalizedDot3(fPrevColorGame.fRaw, fCurrColorGame.fRaw), 1.0f - smoothstep(0.02f, 0.06f, ffxMax(fApart.x, ffxMax(fApart.y, fApart.z))));",
);

/// A pass as we build it: AMD's text, but for `GAME_MATCH`.
fn glsl(pass: &str, half: bool) -> String {
    source(pass, OPTIONS, half).replace(GAME_MATCH.0, GAME_MATCH.1)
}

fn descriptor(kind: u8) -> Option<u32> {
    match kind {
        b's' => Some(2),
        b'i' => Some(3),
        b'u' => Some(6),
        b'b' => Some(7),
        _ => None,
    }
}

struct Pipes {
    /// (pipeline, layout) per pass.
    passes: Vec<(u64, u64)>,
    samplers: [u64; 2],
    /// Uniform blocks, one every 256 bytes: `Flow` for each pyramid level, then those below.
    constants: u64,
    /// The downsampler's counter and the frames since the last reset.
    counters: u64,
}
static PIPES: OnceLock<Option<Pipes>> = OnceLock::new();
const FLOW_SPD: u64 = 7 * 256;
const FRAME: u64 = 8 * 256;
const FIELD_SPD: u64 = 9 * 256;
const COLOUR_SPD: u64 = 10 * 256;

/// Compiles the passes (seconds the first time, so off the render thread). False if this GPU cannot run them.
pub fn build(g: &Gpu) -> bool {
    PIPES.get_or_init(|| {
        let start = Instant::now();
        if !g.formatless_storage {
            return None; // the picture's own format is not among those AMD's shaders could name
        }
        let buffer = |size: u64, usage: u32| std::mem::ManuallyDrop::new(objects::make_buffer(g, size, usage | 0x2, false)).buf;
        let passes = PASSES.iter().map(|(name, text, binds)| {
            let bindings = binds.bytes().enumerate().filter_map(|(i, k)| Some((i as u32, descriptor(k)?)));
            pipeline(g, &format!("fsr3gen-{name}"), &glsl(text, g.half_float), bindings)
        }).collect::<Option<Vec<_>>>()?;
        eprintln!("starlight-rt: FSR 3 frame generation: ready ({} ms)", start.elapsed().as_millis());
        Some(Pipes { passes, samplers: samplers(g), constants: buffer(11 * 256, 0x10), counters: buffer(16, 0x20) })
    }).is_some()
}

/// The passes are built, and the pyramids have all their levels at this size.
pub fn ready(w: u32, h: u32) -> bool {
    w.min(h) >= 128 && PIPES.get().is_some_and(Option::is_some)
}

/// Levels of the optical flow's search.
const LEVELS: usize = 7;

// Our textures (indices into `State::textures`).
/// This frame's and the last one's brightness, swapping every frame, with `LEVELS` mip levels.
const LUMA: usize = 0;
/// Two flows for each level.
const FLOW: usize = 2;
const VECTORS: usize = FLOW + 2 * LEVELS;
const HISTOGRAM: usize = VECTORS + 1;
const PREV_HISTOGRAM: usize = VECTORS + 2;
const SCENE_TEMP: usize = VECTORS + 3;
/// Whether the scene has changed (AMD's scene change detection).
const SCENE: usize = VECTORS + 4;
const DILATED_MOTION: usize = VECTORS + 5;
const DILATED_DEPTH: usize = VECTORS + 6;
const PREV_DEPTH: usize = VECTORS + 7;
const HALFWAY_DEPTH: usize = VECTORS + 8;
const GAME_X: usize = VECTORS + 9;
const GAME_Y: usize = VECTORS + 10;
const FLOW_X: usize = VECTORS + 11;
const FLOW_Y: usize = VECTORS + 12;
const MASK: usize = VECTORS + 13;
const PYRAMID: usize = VECTORS + 14;
/// The last frame's world.
const PREVIOUS: usize = VECTORS + 15;
/// Always 0: no lens distortion.
const ZERO: usize = VECTORS + 16;

struct State {
    /// Render size, output size, format.
    size: [u32; 5],
    textures: Vec<Id>,
    luma: [[u64; LEVELS]; 2],
    pyramid: [u64; 13],
    /// Which `LUMA` is this frame's.
    now: usize,
    frame: u32,
}
static STATE: Mutex<State> = Mutex::new(State { size: [0; 5], textures: Vec::new(), luma: [[0; LEVELS]; 2], pyramid: [0; 13], now: 0, frame: 0 });

/// The optical flow's size at a level: 8×8 blocks of that level's picture.
fn flow_size(w: u32, h: u32, level: usize) -> (u32, u32) {
    (0..level).fold((w.div_ceil(8), h.div_ceil(8)), |(w, h), _| (w.div_ceil(2), h.div_ceil(2)))
}

/// New textures for these sizes (zeroed on `cmd`). False if one could not be made.
fn resize(g: &Gpu, cmd: usize, st: &mut State, size: [u32; 5], world: u64) -> bool {
    st.size = [0; 5];
    for t in st.textures.drain(..) {
        release(t);
    }
    let old = [std::mem::take(&mut st.luma).as_flattened(), &std::mem::take(&mut st.pyramid)].concat();
    g.retire(move |g| old.iter().filter(|v| **v != 0).for_each(|v| call!(g.f, destroy_image_view(g.device, *v, gpu::null()))));
    let [rw, rh, w, h, _] = size;
    let mut list = vec![(13, w, h, LEVELS as u32); 2]; // R8Uint
    list.extend((0..2 * LEVELS).map(|i| flow_size(w, h, i % LEVELS)).chain([flow_size(w, h, 0)]).map(|(w, h)| (64, w, h, 1))); // RG16Sint
    list.extend([(53, 2304, 1, 1), (55, 2304, 1, 1), (53, 3, 1, 1), (53, 3, 1, 1)]); // R32Uint, R32Float
    list.extend([(65, rw, rh, 1), (55, rw, rh, 1)]); // RG16Float, R32Float
    list.extend([(53, rw, rh, 1); 6]);
    list.push((30, rw, rh, 1)); // RG8Unorm
    list.push((115, w / 2, h / 2, (w / 2).max(h / 2).ilog2() + 1)); // RGBA16Float
    list.extend([(world, w, h, 1), (30, 1, 1, 1)]);
    for (format, w, h, mips) in list {
        let id = super::temporal::storage_mips(format, w, h, mips);
        let Some(t) = texture(id) else { return false };
        clear(g, cmd, t, [0.0; 4]);
        st.textures.push(id);
    }
    let level = |t: usize, i: usize| texture(st.textures[t]).map_or(0, |t| objects::make_view(g, t, t.format, t.ty, ((i as u32).min(t.mips - 1), 1), (0, 1)));
    st.luma = std::array::from_fn(|n| std::array::from_fn(|i| level(LUMA + n, i)));
    st.pyramid = std::array::from_fn(|i| level(PYRAMID, i)); // levels it lacks are bound, never written
    st.size = size;
    true
}

/// `cbOF_t`
#[repr(C)]
struct Flow {
    size: [u32; 2],
    level: u32,
    levels: u32,
    frame: u32,
    /// 0: sRGB
    transfer: u32,
    luminance: [f32; 2],
}

/// `cbFI_t` (std140; everything falls into place).
#[repr(C)]
#[derive(Default)]
struct Frame {
    render: [i32; 2],
    display: [i32; 2],
    display_rcp: [f32; 2],
    near: f32,
    far: f32,
    target: [i32; 2],
    mode: i32,
    reset: i32,
    device_to_view: [f32; 4],
    seconds: f32,
    /// The world comes without the interface: AMD's last pass takes that from the finished frame.
    world_only: i32,
    distortion: [i32; 2],
    flow_scale: [f32; 2],
    flow_block: i32,
    flags: u32,
    max_render: [i32; 2],
    half_flow: i32,
    instances: i32,
    rect_base: [i32; 2],
    rect_size: [i32; 2],
    debug_bar: [f32; 3],
    transfer: u32,
    luminance: [f32; 2],
    tan_half_fov: f32,
    pad: i32,
    jitter: [f32; 2],
    motion_scale: [f32; 2],
}

/// Writes the picture halfway between the last call's frame and this one into `out` (`shown`'s size) on `cmd`. After a
/// reset it only takes this frame in, for the next call. False if it cannot.
pub fn generate(g: &Gpu, cmd: usize, t: &Frames, out: &Texture) -> bool {
    let Some(pipes) = PIPES.get().and_then(Option::as_ref) else { return false };
    let (rw, rh, w, h) = (t.depth.width, t.depth.height, t.shown.width, t.shown.height);
    let mut st = STATE.lock().unwrap();
    let size = [rw, rh, w, h, t.world.vk_format];
    let fresh = st.size != size;
    if fresh {
        if !resize(g, cmd, &mut st, size, t.world.format) {
            return false;
        }
        eprintln!("starlight-rt: FSR 3 frame generation: {w}x{h}, motion {rw}x{rh}");
    }
    let reset = t.reset || fresh;
    st.now ^= 1;
    st.frame = if reset { 0 } else { st.frame + 1 };
    let own = |i: usize| texture(st.textures[i]).unwrap();
    let view = |i: usize| own(i).view;
    let set = |offset: u64, data: &[u8]| call!(g.f, cmd_update_buffer(cmd, pipes.constants, offset, data.len() as u64, data.as_ptr().cast()));
    fn bytes<T>(v: &T) -> &[u8] {
        unsafe { std::slice::from_raw_parts((&raw const *v).cast(), size_of::<T>()) }
    }
    // AMD's downsampler: (levels, groups, offset, optical flow's own group count) for 64×64 groups over the picture.
    let spd = |w: u32, h: u32, mips: u32| ([mips, w.div_ceil(64) * h.div_ceil(64), 0, 0, w.div_ceil(64) * h.div_ceil(64), 0, 0, 0], [w.div_ceil(64), h.div_ceil(64), 1]);
    let levels = |w: u32, h: u32| w.max(h).ilog2().min(12);
    let ((flow_spd, flow_groups), (field_spd, field_groups), (colour_spd, colour_groups)) = (spd(w, h, 4), spd(rw, rh, levels(rw, rh)), spd(w, h, levels(w, h)));
    let mut device_to_view = device_to_view(&t.camera);
    device_to_view[1] *= 0.28; // studs to metres
    let (render, display) = ([rw as i32, rh as i32], [w as i32, h as i32]);
    let frame = Frame {
        render, display, target: display, max_render: render, rect_size: display,
        display_rcp: [1.0 / w as f32, 1.0 / h as f32],
        near: t.camera[11], far: super::framegen::FAR,
        reset: reset as i32,
        device_to_view,
        tan_half_fov: device_to_view[2],
        world_only: 1,
        distortion: [1; 2],
        flow_scale: [1.0 / w as f32, 1.0 / h as f32], flow_block: 8,
        motion_scale: [1.0 / rw as f32, 1.0 / rh as f32],
        ..Default::default()
    };

    super::encode::global_barrier(g, cmd);
    for level in 0..LEVELS {
        set(level as u64 * 256, bytes(&Flow { size: [w, h], level: level as u32, levels: LEVELS as u32, frame: st.frame, transfer: 0, luminance: [0.0, 1.0] }));
    }
    set(FLOW_SPD, bytes(&flow_spd));
    set(FRAME, bytes(&frame));
    set(FIELD_SPD, bytes(&field_spd));
    set(COLOUR_SPD, bytes(&colour_spd));
    let zeroed: &[usize] = if reset { &[SCENE_TEMP, SCENE, HISTOGRAM, PREV_HISTOGRAM, LUMA, LUMA + 1] } else { &[PREV_DEPTH, HALFWAY_DEPTH] };
    for &i in zeroed {
        clear(g, cmd, own(i), [0.0; 4]);
    }
    if fresh {
        call!(g.f, cmd_fill_buffer(cmd, pipes.counters, 0, !0, 0));
    }
    super::encode::global_barrier(g, cmd);

    // `handles`: a view for each image binding, the offset for each uniform one, anything for the rest.
    let run = |pass: usize, handles: &[u64], groups: [u32; 3]| {
        let kinds = PASSES[pass].2;
        debug_assert_eq!(kinds.len(), handles.len());
        let slots = kinds.bytes().zip(handles).enumerate().filter_map(|(i, (kind, &handle))| {
            let ty = descriptor(kind)?;
            Some(match kind {
                b'u' => (i as u32, ty, pipes.constants, handle),
                b'b' => (i as u32, ty, pipes.counters, 0),
                _ => (i as u32, ty, handle, 0),
            })
        });
        dispatch(g, cmd, pipes.passes[pass], pipes.samplers, slots, groups);
    };
    let over = |w: u32, h: u32| [w.div_ceil(8), h.div_ceil(8), 1];

    // Optical flow, from the coarsest level to the finest.
    let (now, before) = (&st.luma[st.now], &st.luma[st.now ^ 1]);
    run(PREPARE_LUMA, &[t.world.view, now[0], 0], [w.div_ceil(2).div_ceil(16), h.div_ceil(2).div_ceil(16), 1]);
    run(LUMA_PYRAMID, &[now, &[0, FLOW_SPD][..]].concat(), flow_groups);
    run(SCENE_HISTOGRAM, &[now[0], view(HISTOGRAM), 0], [(w / 4 / 3).div_ceil(32), 16, 9]);
    run(DIVERGENCE, &[view(HISTOGRAM), view(PREV_HISTOGRAM), view(SCENE_TEMP), view(SCENE), 0], [9, 3, 1]);
    for level in (0..LEVELS).rev() {
        let constants = level as u64 * 256;
        let flow = |side: usize, level: usize| view(FLOW + side * LEVELS + level);
        let side = st.now ^ (level & 1);
        let (found, filtered) = (flow(side, level), if level == 0 { view(VECTORS) } else { flow(side ^ 1, level) });
        run(SEARCH, &[now[level], before[level], found, view(SCENE), constants], [((w >> level).div_ceil(4) * 16).div_ceil(64), (h >> level).div_ceil(16), 1]);
        let (fw, fh) = flow_size(w, h, level);
        run(FILTER, &[found, filtered, constants], [fw.div_ceil(16), fh.div_ceil(4), 1]);
        if level > 0 {
            let (fw, fh) = flow_size(w, h, level - 1);
            run(SCALE, &[now[level], before[level], filtered, flow(side ^ 1, level - 1), view(SCENE), constants], [fw.div_ceil(4), fh.div_ceil(4), 1]);
        }
    }

    run(SETUP, &[view(SCENE), view(GAME_X), view(GAME_Y), view(FLOW_X), view(FLOW_Y), view(MASK), 0, FRAME], over(rw, rh));
    if !reset {
        let (motion, depth, previous, world, zero) = (view(DILATED_MOTION), view(DILATED_DEPTH), view(PREVIOUS), t.world.view, view(ZERO));
        run(DILATE, &[t.motion.view, t.depth.view, view(PREV_DEPTH), motion, depth, FRAME], over(rw, rh));
        run(RECONSTRUCT_DEPTH, &[motion, depth, world, zero, view(HALFWAY_DEPTH), FRAME], over(rw, rh));
        run(GAME_FIELD, &[motion, depth, previous, world, zero, view(GAME_X), view(GAME_Y), FRAME], over(rw, rh));
        run(FIELD_PYRAMID, &[&[view(GAME_X), view(GAME_Y), 0], &st.pyramid[..], &[FRAME, FIELD_SPD]].concat(), field_groups);
        run(FLOW_FIELD, &[view(VECTORS), view(SCENE), depth, previous, world, 0, view(FLOW_X), view(FLOW_Y), FRAME], over(w / 8, h / 8));
        run(DISOCCLUSION, &[view(GAME_X), view(GAME_Y), view(PREV_DEPTH), depth, view(HALFWAY_DEPTH), view(PYRAMID), zero, view(MASK), FRAME], over(rw, rh));
        run(INTERPOLATE, &[view(GAME_X), view(GAME_Y), view(FLOW_X), view(FLOW_Y), previous, world, view(MASK), view(PYRAMID), 0, out.view, FRAME], over(w, h));
        run(COLOUR_PYRAMID, &[&[out.view, 0], &st.pyramid[..], &[FRAME, COLOUR_SPD]].concat(), colour_groups);
        run(INPAINT, &[view(SCENE), view(PYRAMID), t.shown.view, world, 0, 0, 0, out.view, FRAME], over(w, h));
    }
    super::framegen::copy(g, cmd, t.world, own(PREVIOUS));
    true
}

/// For the self-test: where the optical flow says each 8×8 block of the last frame's world came from, in pixels.
pub fn flow(g: &Gpu) -> (u32, Vec<[i16; 2]>) {
    let st = STATE.lock().unwrap();
    let Some(t) = st.textures.get(VECTORS).and_then(|&t| texture(t)) else { return (1, Vec::new()) };
    let n = (t.width * t.height) as usize;
    let b = objects::make_buffer(g, n as u64 * 4, 0x2, true);
    let region = BufferImageCopy {
        image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
        image_extent: Extent3D { width: t.width, height: t.height, depth: 1 },
        ..unsafe { std::mem::zeroed() }
    };
    super::encode::immediate(g, |cmd| call!(g.f, cmd_copy_image_to_buffer(cmd, t.image, 1, b.buf, 1, &region)));
    (t.width, unsafe { std::slice::from_raw_parts(b.ptr.cast::<[i16; 2]>(), n) }.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_whole() {
        assert_eq!((size_of::<Frame>(), size_of::<Flow>()), (176, 32));
        for (name, text, binds) in PASSES {
            let s = glsl(text, true);
            assert_eq!(s.contains(GAME_MATCH.1), name == "interpolate", "{name}");
            // Every binding the shader declares is one we list, of the kind we say.
            for l in s.lines().filter(|l| l.starts_with("#define FFX_") && l.contains("_BIND_")) {
                let mut words = l.split_whitespace().skip(1);
                let (what, number) = (words.next().unwrap(), words.next().unwrap().parse::<usize>().unwrap());
                let kind = binds.as_bytes()[number];
                let right = match what {
                    w if w.contains("_COUNTERS") => kind == b'b',
                    w if w.contains("_CB_") => kind == b'u',
                    w if w.contains("_SRV_") => kind == b's' || kind == b'-',
                    _ => kind == b'i',
                };
                assert!(right, "{name}: {what} {number}");
            }
            assert!(!s.contains("binding = 100"), "{name}");
        }
    }

    #[test]
    fn flow_sizes() {
        assert_eq!((flow_size(1920, 1080, 0), flow_size(1920, 1080, 1), flow_size(1920, 1080, 6)), ((240, 135), (120, 68), (4, 3)));
    }
}

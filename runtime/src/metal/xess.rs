//! XeSS Super Resolution, on with `STARLIGHT_XESS=1` (implies `STARLIGHT_TEMPORAL=1`; the launcher's upscaler choice
//! "xess"). Intel publishes no Linux library, so its unmodified Windows one, `libxess.dll` in `$STARLIGHT_XESS_DIR`
//! (default `~/.local/share/starlight/xess`), runs through `crate::pe` and records its compute work on our Vulkan
//! command buffer. Inputs are those of `dlss`.

use super::gpu::{self, Gpu, call};
use super::objects::Texture;
use super::vk::*;
use crate::pe::Dll;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub fn enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_XESS").is_ok_and(|v| v == "1"))
}

/// XeSS turned out to be unusable here (reported once).
static FAILED: AtomicBool = AtomicBool::new(false);

/// XeSS is on, its library loaded and it works (otherwise the jitter would only add shimmer: FSR 1 takes over).
pub fn available() -> bool {
    dll().is_some() && !FAILED.load(Relaxed)
}

fn dll() -> Option<&'static Dll> {
    static D: OnceLock<Option<Dll>> = OnceLock::new();
    D.get_or_init(|| {
        if !enabled() {
            return None;
        }
        let dir = std::env::var_os("STARLIGHT_XESS_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/starlight/xess")
        });
        Dll::load(&dir.join("libxess.dll")).map_err(|e| eprintln!("starlight-rt: XeSS: {e}")).ok()
    })
    .as_ref()
}

/// Calls an export returning `xess_result_t`; warnings (positive) count as success.
fn xess(name: &str, args: &[usize]) -> bool {
    match dll().and_then(|d| d.call(name, args)).map(|r| r as i32) {
        Some(r) if r >= 0 => true,
        Some(r) => {
            eprintln!("starlight-rt: XeSS: {name} failed ({r})");
            false
        }
        None => false,
    }
}

fn list(name: &str, owner: &[usize], tail: &[usize]) -> Vec<*const c_char> {
    let (mut n, mut p) = (0u32, std::ptr::null::<*const c_char>());
    let args = [owner, &[&raw mut n as usize, &raw mut p as usize], tail].concat();
    if !available() || !xess(name, &args) || p.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
}

/// Extensions XeSS needs (empty without it). The names live in the library.
pub fn instance_extensions() -> Vec<*const c_char> {
    let mut api = 0u32;
    list("xessVKGetRequiredInstanceExtensions", &[], &[&raw mut api as usize])
}
pub fn device_extensions(instance: usize, phys: usize) -> Vec<*const c_char> {
    list("xessVKGetRequiredDeviceExtensions", &[instance, phys], &[])
}
/// Switches on the features XeSS needs in a `VkDeviceCreateInfo` chain; returns the chain to use.
pub fn device_features(instance: usize, phys: usize, chain: *const c_void) -> *const c_void {
    let mut p = chain;
    if available() && xess("xessVKGetRequiredDeviceFeatures", &[instance, phys, &raw mut p as usize]) { p } else { chain }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct View {
    view: u64,
    image: u64,
    range: ImageSubresourceRange,
    format: u32,
    width: u32,
    height: u32,
}

/// xess_vk_execute_params_t.
#[repr(C)]
#[derive(Default)]
struct Execute {
    color: View,
    motion: View,
    depth: View,
    exposure: View,
    responsive: View,
    output: View,
    jitter: [f32; 2],
    exposure_scale: f32,
    reset: u32,
    input: [u32; 2],
    /// Base coordinates in each texture (all 0).
    bases: [[u32; 2]; 6],
}

/// xess_vk_init_params_t.
#[repr(C)]
#[derive(Default)]
struct Init {
    output: [u32; 2],
    quality: u32,
    flags: u32,
    node_masks: [u32; 2],
    buffer_heap: u64,
    buffer_offset: u64,
    texture_heap: u64,
    texture_offset: u64,
    cache: u64,
}
const INVERTED_DEPTH: u32 = 1 << 1;
const LDR_COLOR: u32 = 1 << 6;

#[derive(Default)]
struct State {
    context: usize,
    size: (u32, u32, u32, u32),
}
static STATE: Mutex<State> = Mutex::new(State { context: 0, size: (0, 0, 0, 0) });

extern "win64" fn log(message: *const c_char, _level: u32) {
    eprintln!("starlight-rt: XeSS: {}", unsafe { CStr::from_ptr(message) }.to_string_lossy().trim_end());
}

fn create(g: &Gpu) -> Option<usize> {
    let mut context = 0usize;
    if !xess("xessVKCreateContext", &[g.instance, g.phys, g.device, &raw mut context as usize]) {
        return None;
    }
    let level = if crate::pe::debug() { 0 } else { 2 };
    xess("xessSetLoggingCallback", &[context, level, log as *const () as usize]);
    Some(context)
}

/// Intel's quality setting for a scale: 100 ultra performance (3.0×) … 105 ultra quality plus (1.3×), 106 native.
fn quality(scale: f32) -> u32 {
    match scale {
        s if s > 2.65 => 100,
        s if s > 2.15 => 101, // 2.3×
        s if s > 1.85 => 102, // 2.0×
        s if s > 1.6 => 103,  // 1.7×
        s if s > 1.4 => 104,  // 1.5×
        s if s > 1.1 => 105,
        _ => 106,
    }
}

fn view(t: &Texture) -> View {
    View { view: t.view, image: t.image, range: ImageSubresourceRange { aspect_mask: 1, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 },
           format: t.vk_format, width: t.width, height: t.height }
}

/// Upscales `color` into `out` on `cmd` (outside any render pass). False if XeSS is not usable.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(g: &Gpu, cmd: usize, color: &Texture, depth: &Texture, motion: &Texture, out: &Texture, jitter: (f32, f32), reset: bool) -> bool {
    if !available() {
        return false;
    }
    let mut st = STATE.lock().unwrap();
    let size = (color.width, color.height, out.width, out.height);
    let fresh = st.size != size;
    if fresh {
        FAILED.store(true, Relaxed); // until all of this worked
        if st.context == 0 {
            st.context = match create(g) { Some(c) => c, None => return false };
        } else {
            g.wait_submitted(); // XeSS frees what the last frames used
        }
        let start = std::time::Instant::now();
        let init = Init { output: [out.width, out.height], quality: quality(out.width as f32 / color.width as f32), flags: INVERTED_DEPTH | LDR_COLOR, ..Default::default() };
        if !xess("xessVKInit", &[st.context, &raw const init as usize]) {
            return false;
        }
        eprintln!("starlight-rt: XeSS: {}x{} -> {}x{} (quality {}, set up in {} ms, texture LOD bias {:.2})",
                  size.0, size.1, size.2, size.3, init.quality, start.elapsed().as_millis(), super::upscale::lod_bias());
        st.size = size;
        FAILED.store(false, Relaxed);
    }
    let p = Execute {
        color: view(color), motion: view(motion), depth: view(depth), output: view(out),
        jitter: [jitter.0, jitter.1], exposure_scale: 1.0, reset: (reset || fresh) as u32, input: [color.width, color.height],
        ..Default::default()
    };
    // Our images stay in the GENERAL layout; XeSS reads its inputs as SHADER_READ_ONLY_OPTIMAL.
    const GENERAL: u32 = 1;
    const READ_ONLY: u32 = 5;
    let inputs = [color, motion, depth];
    for t in inputs {
        super::encode::image_barrier(g, cmd, t.image, 1, GENERAL, READ_ONLY);
    }
    let ok = xess("xessVKExecute", &[st.context, cmd, &raw const p as usize]);
    for t in inputs {
        super::encode::image_barrier(g, cmd, t.image, 1, READ_ONLY, GENERAL);
    }
    FAILED.store(!ok, Relaxed);
    ok
}

/// `--xess`: upscales a still, finely striped picture from 32 jittered half-size frames, with our jitter sign and with
/// the opposite one, then the same picture moving, and prints how far each result is from the picture drawn at full
/// size (dB, higher is closer). Writes the first result to `out`.
pub fn selftest(out_path: &str) -> Result<(), String> {
    unsafe {
        for (k, v) in [(c"STARLIGHT_XESS", c"1"), (c"STARLIGHT_METAL", c"1")] {
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
        }
        crate::appkit::sdl::SDL_SetHint(c"SDL_VIDEO_DRIVER".as_ptr(), c"offscreen".as_ptr());
        crate::appkit::sdl::SDL_Init(crate::appkit::sdl::INIT_VIDEO);
    }
    crate::shims::pthread::init_main_thread();
    crate::objc::foundation::init();
    let g = gpu::gpu();
    if !available() {
        return Err("libxess.dll did not load".into());
    }
    const W: u32 = 1280;
    const H: u32 = 720;
    let texture = |format, w, h| super::objects::texture(super::temporal::storage_texture(format, w, h)).ok_or("no texture");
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
        let r = super::objects::Region { x: 0, y: 0, z: 0, w: t.width as u64, h: t.height as u64, d: 1 };
        super::encode::upload(g, t, r, 0, 0, bytes.as_ptr(), bytes.len() as u64 / t.height as u64, 0);
    };
    put(depth, &0.01f32.to_le_bytes().repeat((W * H / 4) as usize));
    for (what, sign, speed) in [("still", 1.0, 0.0), ("still, jitter flipped", -1.0, 0.0), ("moving", 1.0, 3.0), ("moving, motion flipped", 1.0, -3.0)] {
        // The picture moves right by |speed| output pixels a frame; motion vectors: previous minus current, input pixels.
        put(motion, &[half(-speed / 2.0), 0, 0, 0].map(u16::to_le_bytes).concat().repeat((W * H / 4) as usize));
        for i in 0..32u32 {
            let shift = f32::abs(speed) * i as f32;
            let j = (super::temporal::halton(i + 1, 2) - 0.5, super::temporal::halton(i + 1, 3) - 0.5);
            // The viewport shift moves the picture by +j, so the sample at a pixel shows what lies at -j.
            put(color, &draw(W / 2, H / 2, &|x, y| ((x - j.0) * 2.0 - shift, (y - j.1) * 2.0)));
            let mut ok = false;
            super::encode::immediate(g, |cmd| ok = evaluate(g, cmd, color, depth, motion, out, (j.0 * sign, j.1 * sign), i == 0));
            if !ok {
                return Err(format!("{what}: frame {i} failed"));
            }
        }
        let b = super::objects::make_buffer(g, (W * H * 4) as u64, 0x2, true);
        let region = BufferImageCopy {
            image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_extent: Extent3D { width: W, height: H, depth: 1 },
            ..unsafe { std::mem::zeroed() }
        };
        super::encode::immediate(g, |cmd| call!(g.f, cmd_copy_image_to_buffer(cmd, out.image, 1, b.buf, 1, &region)));
        let got = unsafe { std::slice::from_raw_parts(b.ptr, (W * H * 4) as usize) };
        let want = draw(W, H, &|x, y| (x - f32::abs(speed) * 31.0, y));
        let error: f64 = got.iter().zip(&want).map(|(a, b)| (*a as f64 - *b as f64).powi(2)).sum::<f64>() / got.len() as f64;
        println!("{what}: {:.1} dB", 10.0 * (255.0f64.powi(2) / error).log10());
        if what == "still" {
            let rgb: Vec<u8> = got.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            std::fs::write(out_path, [format!("P6\n{W} {H}\n255\n").into_bytes(), rgb].concat()).map_err(|e| e.to_string())?;
        }
    }
    // Its price per frame at 1920x1080 from half size (which also sets XeSS up again for a new size).
    let (color, depth, motion, out) = (texture(70, 960, 540)?, texture(55, 960, 540)?, texture(115, 960, 540)?, texture(115, 1920, 1080)?);
    let run = |n: u32| {
        // One upscale per submission, as in a game: XeSS reuses its descriptor sets after a few frames.
        let (mut cpu, start) = (std::time::Duration::ZERO, std::time::Instant::now());
        for _ in 0..n {
            super::encode::immediate(g, |cmd| {
                let t = std::time::Instant::now();
                evaluate(g, cmd, color, depth, motion, out, (0.0, 0.0), false);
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

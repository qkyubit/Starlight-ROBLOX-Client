//! XeSS Super Resolution, on with `STARLIGHT_XESS=1` (implies `STARLIGHT_TEMPORAL=1`; the launcher's upscaler choice
//! "xess"). Intel publishes no Linux library, so its unmodified Windows one, `libxess.dll` in `$STARLIGHT_XESS_DIR`
//! (default `~/.local/share/starlight/xess`), runs through `crate::pe` and records its compute work on our Vulkan
//! command buffer. Inputs are those of `dlss`.

use super::gpu::Gpu;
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
pub fn evaluate(g: &Gpu, cmd: usize, color: &Texture, t: &super::temporal::Inputs, out: &Texture, reset: bool) -> bool {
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
        color: view(color), motion: view(t.motion), depth: view(t.depth), output: view(out),
        jitter: [t.jitter.0, t.jitter.1], exposure_scale: 1.0, reset: (reset || fresh) as u32, input: [color.width, color.height],
        ..Default::default()
    };
    // Our images stay in the GENERAL layout; XeSS reads its inputs as SHADER_READ_ONLY_OPTIMAL.
    const GENERAL: u32 = 1;
    const READ_ONLY: u32 = 5;
    let inputs = [color, t.motion, t.depth];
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

/// `--xess`: `upscale::selftest` for XeSS.
pub fn selftest(out: &str) -> Result<(), String> {
    super::upscale::selftest(out, c"STARLIGHT_XESS", &|_| available(), &evaluate)
}

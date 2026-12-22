//! DLSS Super Resolution (Phase 7), on with `STARLIGHT_DLSS=1` (implies `STARLIGHT_TEMPORAL=1`).
//! NVIDIA's DLSS SDK is not ours to ship (user, 2026-12-18): its files live in `$STARLIGHT_DLSS_DIR`
//! (default `~/.local/share/starlight/dlss`): the DLSS model `libnvidia-ngx-dlss.so.*` and `libstarlight-ngx.so`,
//! linked on the user's machine from the SDK's `libnvsdk_ngx.a` (`cc -shared -Wl,--whole-archive libnvsdk_ngx.a
//! -Wl,--no-whole-archive -lstdc++ -ldl`). That gives the SDK's documented C API, which forwards to the driver's
//! `libnvidia-ngx.so`. Inputs come from `temporal`: Roblox's scene colour, our single-sample depth copy (reverse-Z),
//! camera motion vectors (render resolution, pixels, unjittered) and the viewport jitter.
//! DLSS Frame Generation (`generate`) goes through the same library, with one more model file of the SDK
//! (`libnvidia-ngx-dlssg.so.*`); `framegen` decides when it runs and shows its pictures.

use super::gpu::Gpu;
use super::objects::Texture;
use std::ffi::{CString, c_char, c_void};
use std::sync::{Mutex, OnceLock};

type P = *mut c_void;

#[allow(non_snake_case)]
struct Ngx {
    RequiredExtensions: unsafe extern "C" fn(*mut u32, *mut *const *const c_char, *mut u32, *mut *const *const c_char) -> u32,
    InitProject: unsafe extern "C" fn(*const c_char, u32, *const c_char, *const i32, usize, usize, usize, usize, usize, *const CommonInfo, u32) -> u32,
    GetCapabilityParameters: unsafe extern "C" fn(*mut P) -> u32,
    CreateFeature1: unsafe extern "C" fn(usize, usize, u32, P, *mut P) -> u32,
    EvaluateFeature_C: unsafe extern "C" fn(usize, P, P, P) -> u32,
    FeatureDeviceExtensions: unsafe extern "C" fn(usize, usize, *const Discovery, *mut u32, *mut *const super::vk::ExtensionProperties) -> u32,
    ReleaseFeature: unsafe extern "C" fn(P) -> u32,
    SetUI: unsafe extern "C" fn(P, *const c_char, u32),
    SetI: unsafe extern "C" fn(P, *const c_char, i32),
    SetF: unsafe extern "C" fn(P, *const c_char, f32),
    SetPtr: unsafe extern "C" fn(P, *const c_char, *mut c_void),
    GetI: unsafe extern "C" fn(P, *const c_char, *mut i32) -> u32,
}
unsafe impl Send for Ngx {}
unsafe impl Sync for Ngx {}

#[repr(C)]
struct CommonInfo {
    paths: *const *const i32,
    path_count: u32,
    internal: *mut c_void,
    log: Option<unsafe extern "C" fn(*const c_char, u32, u32)>,
    log_level: u32,
    disable_other_sinks: bool,
}

#[repr(C)]
#[derive(Default)]
struct ResourceVk {
    view: u64,
    image: u64,
    aspect: u32,
    base_mip: u32,
    mips: u32,
    base_layer: u32,
    layers: u32,
    format: u32,
    width: u32,
    height: u32,
    ty: u32, // 0: image view
    read_write: bool,
}

/// NVSDK_NGX_FeatureDiscoveryInfo, identified by our project ID.
#[repr(C)]
struct Discovery {
    version: u32,
    feature: u32,
    id_type: u32,
    project: *const c_char,
    engine_type: u32,
    engine_version: *const c_char,
    data_path: *const i32,
    info: *const CommonInfo,
}

/// A GUID of our own; engine type 0 = custom.
const PROJECT: &std::ffi::CStr = c"6c6f0f3e-5d3b-4f71-9b5e-7374726c6974";
const VERSION_API: u32 = 0x15;
const FEATURE_SUPER_SAMPLING: u32 = 1;
const FEATURE_FRAME_GENERATION: u32 = 11;
const SUCCESS: u32 = 1;

pub fn enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_DLSS").is_ok_and(|v| v == "1") && !super::xess::enabled())
}

/// DLSS is on and its library loaded (without it the jitter would only add shimmer: FSR 1 takes over).
pub fn available() -> bool {
    enabled() && ngx().is_some()
}

fn dir() -> std::path::PathBuf {
    std::env::var_os("STARLIGHT_DLSS_DIR").map(Into::into).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/starlight/dlss")
    })
}

#[allow(clippy::missing_transmute_annotations)] // dlsym results to the matching fn pointer types
fn ngx() -> Option<&'static Ngx> {
    static N: OnceLock<Option<Ngx>> = OnceLock::new();
    N.get_or_init(|| {
        if !enabled() && !super::framegen::enabled() {
            return None;
        }
        let path = CString::new(dir().join("libstarlight-ngx.so").into_os_string().into_encoded_bytes()).ok()?;
        let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            eprintln!("starlight-rt: DLSS: cannot load {} (see metal/dlss.rs for how it is made)", path.to_string_lossy());
            return None;
        }
        macro_rules! sym {
            ($n:literal) => {{
                let p = unsafe { libc::dlsym(lib, concat!($n, "\0").as_ptr().cast()) };
                if p.is_null() {
                    eprintln!("starlight-rt: DLSS: {} missing", $n);
                    return None;
                }
                unsafe { std::mem::transmute(p) }
            }};
        }
        Some(Ngx {
            RequiredExtensions: sym!("NVSDK_NGX_VULKAN_RequiredExtensions"),
            InitProject: sym!("NVSDK_NGX_VULKAN_Init_with_ProjectID"),
            GetCapabilityParameters: sym!("NVSDK_NGX_VULKAN_GetCapabilityParameters"),
            CreateFeature1: sym!("NVSDK_NGX_VULKAN_CreateFeature1"),
            EvaluateFeature_C: sym!("NVSDK_NGX_VULKAN_EvaluateFeature_C"),
            FeatureDeviceExtensions: sym!("NVSDK_NGX_VULKAN_GetFeatureDeviceExtensionRequirements"),
            ReleaseFeature: sym!("NVSDK_NGX_VULKAN_ReleaseFeature"),
            SetUI: sym!("NVSDK_NGX_Parameter_SetUI"),
            SetI: sym!("NVSDK_NGX_Parameter_SetI"),
            SetF: sym!("NVSDK_NGX_Parameter_SetF"),
            SetPtr: sym!("NVSDK_NGX_Parameter_SetVoidPointer"),
            GetI: sym!("NVSDK_NGX_Parameter_GetI"),
        })
    })
    .as_ref()
}

/// Instance and device extensions NGX needs (empty without DLSS). The names live in the NGX library.
pub fn extensions() -> (Vec<*const c_char>, Vec<*const c_char>) {
    let Some(n) = ngx() else { return (Vec::new(), Vec::new()) };
    let (mut ic, mut dc) = (0u32, 0u32);
    let (mut ip, mut dp): (*const *const c_char, *const *const c_char) = (std::ptr::null(), std::ptr::null());
    if unsafe { (n.RequiredExtensions)(&mut ic, &mut ip, &mut dc, &mut dp) } != SUCCESS || ip.is_null() || dp.is_null() {
        return (Vec::new(), Vec::new());
    }
    unsafe { (std::slice::from_raw_parts(ip, ic as usize).to_vec(), std::slice::from_raw_parts(dp, dc as usize).to_vec()) }
}

fn wide(s: &str) -> Vec<i32> {
    s.chars().map(|c| c as i32).chain([0]).collect()
}

unsafe extern "C" fn log(msg: *const c_char, _level: u32, _feature: u32) {
    let m = unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy();
    eprintln!("starlight-rt: NGX: {}", m.trim_end());
}

/// NGX is not thread-safe: one call at a time.
static NGX: Mutex<()> = Mutex::new(());

struct Feature {
    handle: P,
    params: P,
    size: (u32, u32, u32, u32),
}
unsafe impl Send for Feature {}

/// None: not tried; Some(None): NGX unusable; Some(Some(params)): initialised.
static STATE: Mutex<(Option<Option<usize>>, Option<Feature>)> = Mutex::new((None, None));

/// Runs `f` with NGX's application data folder and settings (where its feature libraries are, our log).
fn with_info<R>(f: impl FnOnce(*const i32, &CommonInfo) -> R) -> R {
    let data = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/starlight/ngx");
    let _ = std::fs::create_dir_all(&data);
    let data = wide(&data.to_string_lossy());
    let model_dir = wide(&dir().to_string_lossy());
    let paths = [model_dir.as_ptr()];
    let debug = std::env::var_os("STARLIGHT_DEBUG_METAL").is_some();
    f(data.as_ptr(), &CommonInfo { paths: paths.as_ptr(), path_count: 1, internal: std::ptr::null_mut(), log: Some(log),
                                   log_level: if debug { 1 } else { 0 }, disable_other_sinks: true })
}

/// Device extensions frame generation needs on this GPU (empty when it is off).
pub fn frame_generation_extensions(instance: usize, phys: usize) -> Vec<*const c_char> {
    let Some(n) = ngx().filter(|_| super::framegen::enabled()) else { return Vec::new() };
    let (mut count, mut list) = (0u32, std::ptr::null());
    let r = with_info(|data_path, info| {
        let d = Discovery { version: VERSION_API, feature: FEATURE_FRAME_GENERATION, id_type: 1, project: PROJECT.as_ptr(), engine_type: 0,
                            engine_version: c"0.1".as_ptr(), data_path, info };
        unsafe { (n.FeatureDeviceExtensions)(instance, phys, &d, &mut count, &mut list) }
    });
    if r != SUCCESS || list.is_null() {
        return Vec::new();
    }
    // The list is NGX's own and stays.
    unsafe { std::slice::from_raw_parts(list, count as usize) }.iter().map(|e| e.extension_name.as_ptr()).collect()
}

/// Starts NGX on the device (once, for all its features).
fn start(g: &Gpu, n: &Ngx) -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        // No online model downloads by NVIDIA's updater: only the SDK library the user placed (user, 2026-12-18).
        unsafe { libc::setenv(c"__NGX_DISABLE_UPDATER".as_ptr(), c"1".as_ptr(), 1) };
        let lib = unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };
        let gipa = unsafe { libc::dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) } as usize;
        let gdpa = unsafe { libc::dlsym(lib, c"vkGetDeviceProcAddr".as_ptr()) } as usize;
        let r = with_info(|data, info| unsafe { (n.InitProject)(PROJECT.as_ptr(), 0, c"0.1".as_ptr(), data, g.instance, g.phys, g.device, gipa, gdpa, info, VERSION_API) });
        if r != SUCCESS {
            eprintln!("starlight-rt: DLSS: NGX init failed ({r:#x})");
        }
        r == SUCCESS
    })
}

/// NGX's parameters for the feature called `name` ("SuperSampling", "FrameGeneration"), if this GPU and driver have it.
fn capability(g: &Gpu, n: &Ngx, name: &str) -> Option<P> {
    if !start(g, n) {
        return None;
    }
    let mut params: P = std::ptr::null_mut();
    if unsafe { (n.GetCapabilityParameters)(&mut params) } != SUCCESS || params.is_null() {
        eprintln!("starlight-rt: DLSS: no capability parameters");
        return None;
    }
    let get = |what: &str| {
        let (key, mut v) = (CString::new(format!("{name}.{what}")).unwrap(), 0);
        unsafe { (n.GetI)(params, key.as_ptr(), &mut v) };
        v
    };
    if get("Available") == 0 {
        eprintln!("starlight-rt: DLSS: {name} not available{}", if get("NeedsUpdatedDriver") != 0 { " (driver too old)" } else { "" });
        return None;
    }
    eprintln!("starlight-rt: DLSS: {name} ready (model from {})", dir().display());
    Some(params)
}

fn resource(t: &Texture, read_write: bool) -> ResourceVk {
    let depth = super::format::is_depth(t.format);
    ResourceVk { view: t.view, image: t.image, aspect: if depth { 2 } else { 1 }, mips: 1, layers: 1, format: t.vk_format,
                 width: t.width, height: t.height, ty: 0, read_write, ..Default::default() }
}

/// Upscales `color` into `out` on `cmd` (outside any render pass). False if DLSS is not usable.
pub fn evaluate(g: &Gpu, cmd: usize, color: &Texture, t: &super::temporal::Inputs, out: &Texture, reset: bool) -> bool {
    let Some(n) = ngx().filter(|_| enabled()) else { return false };
    let _one = NGX.lock().unwrap();
    let mut st = STATE.lock().unwrap();
    if st.0.is_none() {
        st.0 = Some(capability(g, n, "SuperSampling").map(|p| p as usize));
    }
    let Some(Some(params)) = st.0 else { return false };
    let params = params as P;
    let size = (color.width, color.height, out.width, out.height);
    if st.1.as_ref().is_some_and(|f| f.size != size) && let Some(f) = st.1.take() {
        unsafe { (n.ReleaseFeature)(f.handle) };
    }
    let mut fresh = false;
    if st.1.is_none() {
        unsafe {
            (n.SetUI)(params, c"CreationNodeMask".as_ptr(), 1);
            (n.SetUI)(params, c"VisibilityNodeMask".as_ptr(), 1);
            (n.SetUI)(params, c"Width".as_ptr(), size.0);
            (n.SetUI)(params, c"Height".as_ptr(), size.1);
            (n.SetUI)(params, c"OutWidth".as_ptr(), size.2);
            (n.SetUI)(params, c"OutHeight".as_ptr(), size.3);
            // PerfQuality picks NVIDIA's default model for the ratio (we pass the real sizes): 0 MaxPerf (preset M),
            // 1 Balanced, 2 MaxQuality (K), 3 UltraPerformance (L), 5 DLAA (K).
            let r = size.0 as f32 / size.2 as f32;
            let pq = if r > 0.99 { 5 } else if r >= 0.66 { 2 } else if r >= 0.57 { 1 } else if r >= 0.49 { 0 } else { 3 };
            (n.SetI)(params, c"PerfQualityValue".as_ptr(), pq);
            // One model for every mode (STARLIGHT_DLSS_PRESET, default K).
            if let Some(p) = preset() {
                for k in [c"DLSS.Hint.Render.Preset.DLAA", c"DLSS.Hint.Render.Preset.Quality", c"DLSS.Hint.Render.Preset.Balanced",
                          c"DLSS.Hint.Render.Preset.Performance", c"DLSS.Hint.Render.Preset.UltraPerformance"] {
                    (n.SetUI)(params, k.as_ptr(), p);
                }
            }
            // Flags: MVLowRes (1<<1) | DepthInverted (1<<3). Not HDR, motion vectors without jitter.
            (n.SetI)(params, c"DLSS.Feature.Create.Flags".as_ptr(), (1 << 1) | (1 << 3));
            (n.SetI)(params, c"DLSS.Enable.Output.Subrects".as_ptr(), 0);
        }
        let mut handle: P = std::ptr::null_mut();
        let r = unsafe { (n.CreateFeature1)(g.device, cmd, FEATURE_SUPER_SAMPLING, params, &mut handle) };
        if r != SUCCESS || handle.is_null() {
            eprintln!("starlight-rt: DLSS: create {}x{} -> {}x{} failed ({r:#x})", size.0, size.1, size.2, size.3);
            st.0 = Some(None);
            return false;
        }
        eprintln!("starlight-rt: DLSS: {}x{} -> {}x{} (texture LOD bias {:.2})", size.0, size.1, size.2, size.3, super::upscale::lod_bias());
        st.1 = Some(Feature { handle, params, size });
        fresh = true;
        super::encode::global_barrier(g, cmd);
    }
    let f = st.1.as_ref().unwrap();
    let (mut c, mut d, mut m, mut o) = (resource(color, false), resource(t.depth, false), resource(t.motion, false), resource(out, true));
    let (jx, jy) = jitter_sign(t.jitter);
    unsafe {
        (n.SetPtr)(f.params, c"Color".as_ptr(), (&mut c as *mut ResourceVk).cast());
        (n.SetPtr)(f.params, c"Output".as_ptr(), (&mut o as *mut ResourceVk).cast());
        (n.SetPtr)(f.params, c"Depth".as_ptr(), (&mut d as *mut ResourceVk).cast());
        (n.SetPtr)(f.params, c"MotionVectors".as_ptr(), (&mut m as *mut ResourceVk).cast());
        (n.SetF)(f.params, c"Jitter.Offset.X".as_ptr(), jx);
        (n.SetF)(f.params, c"Jitter.Offset.Y".as_ptr(), jy);
        (n.SetF)(f.params, c"MV.Scale.X".as_ptr(), 1.0);
        (n.SetF)(f.params, c"MV.Scale.Y".as_ptr(), 1.0);
        (n.SetI)(f.params, c"Reset".as_ptr(), (reset || fresh) as i32);
        (n.SetUI)(f.params, c"DLSS.Render.Subrect.Dimensions.Width".as_ptr(), color.width);
        (n.SetUI)(f.params, c"DLSS.Render.Subrect.Dimensions.Height".as_ptr(), color.height);
        (n.SetF)(f.params, c"DLSS.Pre.Exposure".as_ptr(), 1.0);
        (n.SetF)(f.params, c"DLSS.Exposure.Scale".as_ptr(), 1.0);
    }
    let r = unsafe { (n.EvaluateFeature_C)(cmd, f.handle, f.params, std::ptr::null_mut()) };
    if r != SUCCESS {
        eprintln!("starlight-rt: DLSS: evaluate failed ({r:#x})");
        return false;
    }
    true
}

/// What frame generation works from: the finished frame, the same frame without its interface, and the upscaler's
/// depth and motion vectors.
pub struct Frames<'a> {
    pub shown: &'a Texture,
    pub world: &'a Texture,
    pub depth: &'a Texture,
    pub motion: &'a Texture,
    /// Roblox's `ViewProjection`, row-major, this frame's and the last one's.
    pub camera: [f32; 16],
    pub previous: [f32; 16],
    /// Nothing to interpolate from: the next picture is a copy of this one.
    pub reset: bool,
}

/// NGX's parameters and the running feature with its (width, height, format); None: not tried, Some(None): unusable.
type Generator = Option<Option<(usize, Option<(usize, [u32; 5])>)>>;
static GENERATOR: Mutex<Generator> = Mutex::new(None);

/// This GPU, its driver and the installed files can generate frames.
pub fn can_generate(g: &Gpu) -> bool {
    let Some(n) = ngx().filter(|_| super::framegen::enabled()) else { return false };
    let _one = NGX.lock().unwrap();
    GENERATOR.lock().unwrap().get_or_insert_with(|| capability(g, n, "FrameGeneration").map(|p| (p as usize, None))).is_some()
}

/// Writes the picture halfway between the last call's frame and this one into `out` (`shown`'s size and format) on
/// `cmd`. False if frame generation does not work here.
pub fn generate(g: &Gpu, cmd: usize, t: &Frames, out: &Texture) -> bool {
    let Some(n) = ngx().filter(|_| super::framegen::enabled()) else { return false };
    let _one = NGX.lock().unwrap();
    let mut st = GENERATOR.lock().unwrap();
    let Some((params, feature)) = st.get_or_insert_with(|| capability(g, n, "FrameGeneration").map(|p| (p as usize, None))) else { return false };
    let params = *params as P;
    let size = [t.shown.width, t.shown.height, t.shown.vk_format, t.depth.width, t.depth.height];
    if let Some((old, _)) = feature.take_if(|f| f.1 != size) {
        // The GPU may still work with it.
        let release = n.ReleaseFeature;
        g.retire(move |_| {
            let _one = NGX.lock().unwrap();
            unsafe { release(old as P) };
        });
    }
    let fresh = feature.is_none();
    if fresh {
        for (k, v) in [(c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1), (c"DLSSG.Width", size[0]), (c"DLSSG.Height", size[1]), (c"DLSSG.BackbufferFormat", size[2]),
                       (c"DLSSG.InternalWidth", size[3]), (c"DLSSG.InternalHeight", size[4])] {
            unsafe { (n.SetUI)(params, k.as_ptr(), v) };
        }
        let mut handle: P = std::ptr::null_mut();
        let r = unsafe { (n.CreateFeature1)(g.device, cmd, FEATURE_FRAME_GENERATION, params, &mut handle) };
        if r != SUCCESS || handle.is_null() {
            eprintln!("starlight-rt: DLSS: frame generation at {}x{} failed to start ({r:#x})", size[0], size[1]);
            *st = Some(None);
            return false;
        }
        eprintln!("starlight-rt: DLSS: frame generation at {}x{}", size[0], size[1]);
        *feature = Some((handle as usize, size));
        super::encode::global_barrier(g, cmd);
    }
    let handle = feature.as_ref().unwrap().0 as P;
    let mut images = [(c"DLSSG.Backbuffer", resource(t.shown, false)), (c"DLSSG.HUDLess", resource(t.world, false)), (c"DLSSG.Depth", resource(t.depth, false)),
                      (c"DLSSG.MVecs", resource(t.motion, false)), (c"DLSSG.OutputInterpolated", resource(out, true))];
    let mut c = super::framegen::Camera::new(&t.camera, &t.previous);
    let mut matrices = [(c"DLSSG.CameraViewToClip", &mut c.view_to_clip), (c"DLSSG.ClipToCameraView", &mut c.clip_to_view),
                        (c"DLSSG.ClipToPrevClip", &mut c.clip_to_prev), (c"DLSSG.PrevClipToClip", &mut c.prev_to_clip)];
    unsafe {
        for (k, r) in &mut images {
            (n.SetPtr)(params, k.as_ptr(), (r as *mut ResourceVk).cast());
        }
        for (k, m) in &mut matrices {
            (n.SetPtr)(params, k.as_ptr(), m.as_mut_ptr().cast());
        }
        for (k, v) in [(c"DLSSG.MultiFrameCount", 1), (c"DLSSG.MultiFrameIndex", 1), (c"DLSSG.ColorBuffersHDR", 0), (c"DLSSG.DepthInverted", 1),
                       (c"DLSSG.CameraMotionIncluded", 1), (c"DLSSG.Reset", (t.reset || fresh) as u32), (c"DLSSG.NotRenderingGameFrames", 0),
                       (c"DLSSG.OrthoProjection", 0), (c"DLSSG.MvecDilated", 0), (c"DLSSG.MvecJittered", 0), (c"DLSSG.MenuDetectionEnabled", 0)] {
            (n.SetUI)(params, k.as_ptr(), v);
        }
        let axes = [("Pos", c.position), ("Right", c.right), ("Up", c.up), ("Fwd", c.forward)];
        for (axis, v) in axes.iter().flat_map(|(a, v)| ["X", "Y", "Z"].iter().zip(v).map(move |(x, v)| (format!("DLSSG.Camera{a}{x}"), *v))) {
            (n.SetF)(params, CString::new(axis).unwrap().as_ptr(), v);
        }
        for (k, v) in [(c"DLSSG.MvecScaleX", 1.0), (c"DLSSG.MvecScaleY", 1.0), (c"DLSSG.JitterOffsetX", 0.0), (c"DLSSG.JitterOffsetY", 0.0),
                       (c"DLSSG.CameraNear", c.near), (c"DLSSG.CameraFar", super::framegen::FAR), (c"DLSSG.CameraFOV", c.fov), (c"DLSSG.CameraAspectRatio", c.aspect)] {
            (n.SetF)(params, k.as_ptr(), v);
        }
    }
    let r = unsafe { (n.EvaluateFeature_C)(cmd, handle, params, std::ptr::null_mut()) };
    if r != SUCCESS {
        eprintln!("starlight-rt: DLSS: frame generation failed ({r:#x})");
        *st = Some(None); // once is enough: no message per frame
        return false;
    }
    true
}

/// `--dlss`: `upscale::selftest` for DLSS.
pub fn selftest(out: &str) -> Result<(), String> {
    super::upscale::selftest(out, c"STARLIGHT_DLSS", &|_| available(), &evaluate)
}

/// Preset number for `STARLIGHT_DLSS_PRESET` (J 10, K 11, L 12, M 13; NVSDK_NGX_DLSS_Hint_Render_Preset). Default K,
/// NVIDIA's best-quality model (user's pick on Pressure, 2026-12-18); `default` leaves the choice to NVIDIA (M at k=2).
fn preset() -> Option<u32> {
    let v = std::env::var("STARLIGHT_DLSS_PRESET").unwrap_or_else(|_| "K".into());
    match v.to_ascii_uppercase().as_str() {
        "J" => Some(10),
        "K" => Some(11),
        "L" => Some(12),
        "M" => Some(13),
        _ => None,
    }
}

/// Our jitter is the viewport shift (pixels, x right, y down). `STARLIGHT_DLSS_JITTER=-` flips it (for testing which
/// sign DLSS wants).
fn jitter_sign(j: (f32, f32)) -> (f32, f32) {
    static FLIP: OnceLock<bool> = OnceLock::new();
    if *FLIP.get_or_init(|| cfg!(feature = "dev") && std::env::var("STARLIGHT_DLSS_JITTER").is_ok_and(|v| v == "-")) { (-j.0, -j.1) } else { j }
}

//! The Vulkan side shared by all Metal objects: instance, device, queue, memory, submission and completion.
//! One graphics+compute queue (vkQueueSubmit is serialized by a mutex). Every submission signals the next value
//! of one timeline semaphore; a completion thread waits for values and runs what was waiting on them (Metal
//! completed handlers, deferred frees of objects Roblox released while the GPU may still use them).

use super::vk::*;
use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock};

pub struct Gpu {
    pub f: Fns,
    pub instance: usize,
    pub phys: usize,
    pub device: usize,
    pub queue: usize,
    pub family: u32,
    pub props: PhysicalDeviceProperties,
    pub mem: PhysicalDeviceMemoryProperties,
    pub host_image_copy: bool,
    pub eds3: bool,
    /// 16-bit float and integer maths in shaders.
    pub half_float: bool,
    /// Shaders can drop whole triangles (`motion`).
    pub cull_distance: bool,
    /// Compute shaders can ask for full subgroups of 32 (`SubgroupSize`).
    pub subgroups_of_32: bool,
    /// Shaders can read and write storage images whose format they do not name.
    pub formatless_storage: bool,
    queue_lock: Mutex<()>,
    /// A second queue for `pacer`, and its lock (only with frame generation, and where the GPU has one).
    paced: Option<(usize, Mutex<()>)>,
    timeline: u64,
    /// Last value handed to a submission.
    submitted: AtomicU64,
    waiting: Mutex<BTreeMap<u64, Vec<Box<dyn FnOnce() + Send>>>>,
    wake: Condvar,
    /// Command buffers being recorded (not yet committed): objects released meanwhile wait for them too.
    open: Mutex<std::collections::HashMap<usize, Vec<std::sync::Arc<Deferred>>>>,
}

/// `VkPipelineShaderStageRequiredSubgroupSizeCreateInfo`, for a compute stage with `flags: FULL_SUBGROUPS`.
#[repr(C)]
pub struct SubgroupSize {
    pub s_type: u32,
    pub p_next: usize,
    pub size: u32,
}
pub static SUBGROUPS_OF_32: SubgroupSize = SubgroupSize { s_type: 1000225001, p_next: 0, size: 32 };
/// VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT
pub const FULL_SUBGROUPS: u32 = 2;

fn subgroups_of_32(get: usize, phys: usize) -> bool {
    /// `VkPhysicalDeviceSubgroupSizeControlProperties`
    #[repr(C)]
    #[derive(Default)]
    struct Sizes {
        s_type: u32,
        p_next: usize,
        min: u32,
        max: u32,
        max_per_group: u32,
        stages: u32,
    }
    let mut sizes = Sizes { s_type: 1000225000, ..Default::default() };
    let mut p = PhysicalDeviceProperties2 { p_next: (&raw mut sizes).cast(), ..Default::default() };
    if get == 0 {
        return false;
    }
    let get: unsafe extern "C" fn(usize, *mut PhysicalDeviceProperties2) = unsafe { std::mem::transmute(get) };
    unsafe { get(phys, &mut p) };
    (sizes.min..=sizes.max).contains(&32) && sizes.stages & 0x20 != 0
}

/// A free that runs when the last holder (the timeline, or an open command buffer) lets go.
pub struct Deferred(Mutex<Option<Box<dyn FnOnce(&Gpu) + Send>>>);
impl Drop for Deferred {
    fn drop(&mut self) {
        if let Some(f) = self.0.lock().unwrap().take() {
            f(gpu());
        }
    }
}

static GPU: OnceLock<Gpu> = OnceLock::new();

pub fn gpu() -> &'static Gpu {
    GPU.get_or_init(|| {
        let g = unsafe { Gpu::new() }.unwrap_or_else(|e| panic!("starlight-rt: Vulkan: {e}"));
        std::thread::Builder::new().name("vk-complete".into()).spawn(completion_thread).unwrap();
        g
    })
}

pub fn check(what: &str, r: u32) -> Result<(), String> {
    if r == 0 { Ok(()) } else { Err(format!("{what} failed ({})", r as i32)) }
}

macro_rules! call {
    ($fns:expr, $f:ident($($a:expr),* $(,)?)) => { unsafe { ($fns.$f.expect(stringify!($f)))($($a),*) } };
}
pub(crate) use call;

unsafe extern "C" {
    fn SDL_Vulkan_GetInstanceExtensions(count: *mut u32) -> *const *const c_char;
}

type GetProc = unsafe extern "C" fn(usize, *const c_char) -> usize;
fn vulkan() -> Result<GetProc, String> {
    let lib = unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    if lib.is_null() {
        return Err("libvulkan.so.1 not found".into());
    }
    Ok(unsafe { std::mem::transmute::<*mut c_void, GetProc>(libc::dlsym(lib, c"vkGetInstanceProcAddr".as_ptr())) })
}

/// The machine's GPUs: name, "is a separate card", handle. A second one of the same name gets a number.
fn devices(inst: &Fns, instance: usize) -> Vec<(String, bool, usize)> {
    let mut count = 0;
    call!(inst, enumerate_physical_devices(instance, &mut count, std::ptr::null_mut()));
    let mut handles = vec![0usize; count as usize];
    call!(inst, enumerate_physical_devices(instance, &mut count, handles.as_mut_ptr()));
    let mut list: Vec<(String, bool, usize)> = Vec::new();
    for d in handles {
        let mut p = PhysicalDeviceProperties::default();
        call!(inst, get_physical_device_properties(d, &mut p));
        let name = unsafe { CStr::from_ptr(p.device_name.as_ptr()) }.to_string_lossy().into_owned();
        let mut unique = name.clone();
        let mut n = 2;
        while list.iter().any(|g| g.0 == unique) {
            unique = format!("{name} ({n})");
            n += 1;
        }
        list.push((unique, p.device_type == 2, d));
    }
    list
}

/// The GPU the user chose by name (`STARLIGHT_GPU`), else the first separate card, else the first one.
fn pick(list: &[(String, bool, usize)], choice: &str) -> Option<usize> {
    let chosen = list.iter().find(|g| g.0 == choice);
    if chosen.is_none() && !choice.is_empty() {
        eprintln!("starlight-rt: no GPU called {choice}: choosing one");
    }
    chosen.or(list.iter().find(|g| g.1)).or(list.first()).map(|g| g.2)
}

/// `starlight-rt --gpus`: their names as JSON, for the launcher.
pub fn list() -> Result<(), String> {
    let gipa = vulkan()?;
    let pre = Fns::load(|n| unsafe { gipa(0, n.as_ptr().cast()) });
    let app = ApplicationInfo { api_version: (1 << 22) | (3 << 12), ..Default::default() };
    let ici = InstanceCreateInfo { p_application_info: &app, ..Default::default() };
    let mut instance = 0;
    check("vkCreateInstance", call!(pre, create_instance(&ici, std::ptr::null(), &mut instance)))?;
    let inst = Fns::load(|n| unsafe { gipa(instance, n.as_ptr().cast()) });
    println!("{}", serde_json::json!(devices(&inst, instance).iter().map(|g| &g.0).collect::<Vec<_>>()));
    Ok(())
}

/// A function of the instance by its name (0: the driver has none).
pub fn instance_function(instance: usize, name: &CStr) -> usize {
    vulkan().map_or(0, |get| unsafe { get(instance, name.as_ptr()) })
}

impl Gpu {
    unsafe fn new() -> Result<Gpu, String> {
        let gipa = vulkan()?;
        let pre = Fns::load(|n| unsafe { gipa(0, n.as_ptr().cast()) });

        // Instance: SDL's surface extensions (+ the validation layer when asked).
        let mut n = 0;
        let exts = unsafe { SDL_Vulkan_GetInstanceExtensions(&mut n) };
        if exts.is_null() {
            return Err(format!("SDL_Vulkan_GetInstanceExtensions: {}", crate::appkit::sdl_error()));
        }
        let app = ApplicationInfo { api_version: (1 << 22) | (3 << 12), p_application_name: c"Roblox".as_ptr(), ..Default::default() };
        let layers = [c"VK_LAYER_KHRONOS_validation".as_ptr()];
        let validate = std::env::var("STARLIGHT_VK_VALIDATE").is_ok_and(|v| v == "1");
        // NGX (DLSS) and XeSS may need more; only when they are on.
        let (mut more_inst, mut more_dev) = super::dlss::extensions();
        more_inst.extend(super::xess::instance_extensions());
        if crate::appkit::desktop() && !super::child::wayland() {
            more_inst.push(c"VK_KHR_xlib_surface".as_ptr()); // SDL may ask for the XCB one only
        }
        let mut inst_ext: Vec<*const c_char> = unsafe { std::slice::from_raw_parts(exts, n as usize) }.to_vec();
        for e in more_inst {
            if !inst_ext.iter().any(|&x| unsafe { CStr::from_ptr(x) == CStr::from_ptr(e) }) {
                inst_ext.push(e);
            }
        }
        let ici = InstanceCreateInfo {
            p_application_info: &app,
            enabled_extension_count: inst_ext.len() as u32,
            pp_enabled_extension_names: inst_ext.as_ptr() as *mut *const c_char,
            enabled_layer_count: validate as u32,
            pp_enabled_layer_names: layers.as_ptr() as *mut *const c_char,
            ..Default::default()
        };
        let mut instance = 0;
        check("vkCreateInstance", call!(pre, create_instance(&ici, std::ptr::null(), &mut instance)))?;
        let inst = Fns::load(|n| unsafe { gipa(instance, n.as_ptr().cast()) });

        let phys = pick(&devices(&inst, instance), &std::env::var("STARLIGHT_GPU").unwrap_or_default()).ok_or("no Vulkan device")?;
        let mut props = PhysicalDeviceProperties::default();
        call!(inst, get_physical_device_properties(phys, &mut props));
        let mut mem: PhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        call!(inst, get_physical_device_memory_properties(phys, &mut mem));

        let mut qn = 0;
        call!(inst, get_physical_device_queue_family_properties(phys, &mut qn, std::ptr::null_mut()));
        let mut qf = vec![unsafe { std::mem::zeroed::<QueueFamilyProperties>() }; qn as usize];
        call!(inst, get_physical_device_queue_family_properties(phys, &mut qn, qf.as_mut_ptr()));
        let family = qf.iter().position(|q| q.queue_flags & 3 == 3).ok_or("no graphics+compute queue")? as u32;

        // Extensions: required swapchain + push descriptors; optional host image copy and dynamic state 3.
        let mut en = 0;
        call!(inst, enumerate_device_extension_properties(phys, std::ptr::null(), &mut en, std::ptr::null_mut()));
        let mut avail = vec![unsafe { std::mem::zeroed::<ExtensionProperties>() }; en as usize];
        call!(inst, enumerate_device_extension_properties(phys, std::ptr::null(), &mut en, avail.as_mut_ptr()));
        let has = |name: &CStr| avail.iter().any(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) } == name);
        let mut ext: Vec<*const c_char> = vec![c"VK_KHR_swapchain".as_ptr(), c"VK_KHR_push_descriptor".as_ptr()];
        let host_image_copy = has(c"VK_EXT_host_image_copy") && std::env::var("STARLIGHT_VK_NO_HOST_COPY").is_err();
        let eds3 = has(c"VK_EXT_extended_dynamic_state3");
        if host_image_copy {
            ext.push(c"VK_EXT_host_image_copy".as_ptr());
        }
        if eds3 {
            ext.push(c"VK_EXT_extended_dynamic_state3".as_ptr());
        }
        more_dev.extend(super::xess::device_extensions(instance, phys));
        more_dev.extend(super::dlss::frame_generation_extensions(instance, phys));
        for e in more_dev {
            let name = unsafe { CStr::from_ptr(e) };
            // NGX also names the old form of a feature every device has since Vulkan 1.2: the two exclude each other.
            if has(name) && name != c"VK_EXT_buffer_device_address" && !ext.iter().any(|&x| unsafe { CStr::from_ptr(x) } == name) {
                ext.push(e);
            }
        }

        // Features: ask for what Roblox's Metal tier uses, where the device has it.
        let mut hic = PhysicalDeviceHostImageCopyFeatures::default();
        let mut e3 = PhysicalDeviceExtendedDynamicState3FeaturesEXT::default();
        let mut v13 = PhysicalDeviceVulkan13Features::default();
        let mut v12 = PhysicalDeviceVulkan12Features::default();
        let mut f2 = PhysicalDeviceFeatures2::default();
        v12.p_next = (&mut v13 as *mut PhysicalDeviceVulkan13Features).cast();
        v13.p_next = if eds3 { (&mut e3 as *mut PhysicalDeviceExtendedDynamicState3FeaturesEXT).cast() } else { std::ptr::null_mut() };
        if host_image_copy {
            hic.p_next = v13.p_next;
            v13.p_next = (&mut hic as *mut PhysicalDeviceHostImageCopyFeatures).cast();
        }
        f2.p_next = (&mut v12 as *mut PhysicalDeviceVulkan12Features).cast();
        call!(inst, get_physical_device_features2(phys, &mut f2));
        if v13.dynamic_rendering == 0 || v13.synchronization2 == 0 || v12.timeline_semaphore == 0 {
            return Err("device lacks Vulkan 1.3 dynamic rendering, synchronization2 or timeline semaphores".into());
        }
        let have = f2.features;
        let mut want: PhysicalDeviceFeatures = unsafe { std::mem::zeroed() };
        macro_rules! opt { ($($f:ident),*) => { $( want.$f = have.$f; )* } }
        opt!(sampler_anisotropy, depth_clamp, fill_mode_non_solid, independent_blend, texture_compression_bc,
             image_cube_array, shader_storage_image_write_without_format, shader_storage_image_read_without_format, shader_storage_image_extended_formats,
             depth_bias_clamp, fragment_stores_and_atomics, vertex_pipeline_stores_and_atomics, full_draw_index_uint32,
             occlusion_query_precise, sample_rate_shading, dual_src_blend, shader_int64, shader_int16, shader_float64, shader_cull_distance);
        f2.features = want;
        let host_image_copy = host_image_copy && hic.host_image_copy != 0;
        if !host_image_copy {
            v13.p_next = if eds3 { (&mut e3 as *mut PhysicalDeviceExtendedDynamicState3FeaturesEXT).cast() } else { std::ptr::null_mut() };
        }

        let prio = [1.0f32; 2];
        let queues = if super::framegen::enabled() { qf[family as usize].queue_count.min(2) } else { 1 };
        let qci = DeviceQueueCreateInfo { queue_family_index: family, queue_count: queues, p_queue_priorities: prio.as_ptr(), ..Default::default() };
        let dci = DeviceCreateInfo {
            p_next: super::xess::device_features(instance, phys, (&raw const f2).cast()),
            queue_create_info_count: 1,
            p_queue_create_infos: &qci,
            enabled_extension_count: ext.len() as u32,
            pp_enabled_extension_names: ext.as_ptr() as *mut *const c_char,
            ..Default::default()
        };
        let mut device = 0;
        check("vkCreateDevice", call!(inst, create_device(phys, &dci, std::ptr::null(), &mut device)))?;
        let gdpa = inst.get_device_proc_addr.unwrap();
        let f = Fns::load(|n| {
            let p = unsafe { gdpa(device, n.as_ptr().cast()) };
            if p != 0 { p } else { unsafe { gipa(instance, n.as_ptr().cast()) } }
        });
        let mut queue = 0;
        call!(f, get_device_queue(device, family, 0, &mut queue));
        let paced = (queues == 2).then(|| {
            let mut q = 0;
            call!(f, get_device_queue(device, family, 1, &mut q));
            (q, Mutex::new(()))
        });

        let ty = SemaphoreTypeCreateInfo { semaphore_type: 1, initial_value: 0, ..Default::default() };
        let sci = SemaphoreCreateInfo { p_next: (&ty as *const SemaphoreTypeCreateInfo).cast(), ..Default::default() };
        let mut timeline = 0;
        check("vkCreateSemaphore", call!(f, create_semaphore(device, &sci, std::ptr::null(), &mut timeline)))?;

        let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }.to_string_lossy().into_owned();
        eprintln!("starlight-rt: Metal on Vulkan: {name} (host image copy {host_image_copy}, dynamic state 3 {eds3}{})",
                  if validate { ", validation on" } else { "" });
        Ok(Gpu { f, instance, phys, device, queue, family, props, mem, host_image_copy, eds3, half_float: v12.shader_float16 != 0 && want.shader_int16 != 0, cull_distance: want.shader_cull_distance != 0,
                 formatless_storage: want.shader_storage_image_read_without_format != 0 && want.shader_storage_image_write_without_format != 0,
                 subgroups_of_32: v13.subgroup_size_control != 0 && v13.compute_full_subgroups != 0
                     && subgroups_of_32(unsafe { gipa(instance, c"vkGetPhysicalDeviceProperties2".as_ptr()) }, phys), queue_lock: Mutex::new(()), paced,
                 timeline, submitted: AtomicU64::new(0), waiting: Mutex::new(BTreeMap::new()), wake: Condvar::new(),
                 open: Mutex::new(std::collections::HashMap::new()) })
    }

    pub fn device_name(&self) -> String {
        unsafe { CStr::from_ptr(self.props.device_name.as_ptr()) }.to_string_lossy().into_owned()
    }

    /// A memory type with `want` properties (falls back to `fallback`) among `bits`.
    pub fn memory_type(&self, bits: u32, want: u32, fallback: u32) -> u32 {
        let find = |flags: u32| (0..self.mem.memory_type_count).find(|&i| bits & (1 << i) != 0 && self.mem.memory_types[i as usize].property_flags & flags == flags);
        find(want).or_else(|| find(fallback)).expect("no suitable Vulkan memory type")
    }

    pub fn allocate(&self, req: &MemoryRequirements, want: u32, fallback: u32) -> u64 {
        self.allocate_in(req.size, req.memory_type_bits, self.memory_type(req.memory_type_bits, want, fallback))
    }

    /// Allocates `size` bytes of memory type `ty` (one of `bits`). When video memory is full it takes a type in system
    /// RAM with the same host access instead: slower for the GPU to read, but no crash. On a Mac, Metal's memory is
    /// one pool with RAM, so Roblox never budgets for this: other programs can hold most of the VRAM, and on joining
    /// a game Roblox creates hundreds of 12 MB upload buffers at once (Pressure: 4.6 GiB, 2026-12-21).
    pub fn allocate_in(&self, size: u64, bits: u32, ty: u32) -> u64 {
        let alloc = |ty: u32| {
            let ai = MemoryAllocateInfo { allocation_size: size, memory_type_index: ty, ..Default::default() };
            let mut mem = 0;
            let r = call!(self.f, allocate_memory(self.device, &ai, std::ptr::null(), &mut mem));
            (r == 0).then_some(mem)
        };
        if let Some(mem) = alloc(ty) {
            return mem;
        }
        let flags = |i: u32| self.mem.memory_types[i as usize].property_flags;
        let host = flags(ty) & (MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT);
        let ram = (0..self.mem.memory_type_count).find(|&i| bits & (1 << i) != 0 && flags(i) & MEMORY_DEVICE_LOCAL == 0 && flags(i) & host == host);
        if let Some(mem) = ram.filter(|&i| i != ty).and_then(alloc) {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| eprintln!("starlight-rt: video memory is full: new GPU memory comes from system RAM while it is (slower; programs holding VRAM, e.g. local AI models, cause this)"));
            return mem;
        }
        panic!("starlight-rt: vkAllocateMemory({size} bytes) failed: video memory and system RAM are both full");
    }

    /// The GPU's own memory in bytes (an integrated one's share of the RAM).
    pub fn vram(&self) -> u64 {
        self.mem.memory_heaps[..self.mem.memory_heap_count as usize].iter().filter(|h| h.flags & 1 != 0).map(|h| h.size).max().unwrap_or(4 << 30)
    }
    /// Whether an image with these memory types can lie in the GPU's main memory. The CPU can write into it directly (host
    /// image copy) only where it can reach that memory, which the driver says per image: no type at all, it seems, on a GTX 1050 Ti
    /// (crash report, 2026-12-23), only a window of about 256 MB on NVIDIA cards without Resizable BAR.
    pub fn in_main_memory(&self, bits: u32) -> bool {
        in_main_memory(&self.mem, bits)
    }
    pub fn is_host_visible(&self, bits: u32, want: u32, fallback: u32) -> bool {
        self.mem.memory_types[self.memory_type(bits, want, fallback) as usize].property_flags & MEMORY_HOST_VISIBLE != 0
    }

    /// Submits command buffers (with optional binary semaphores to wait on / signal) and returns the timeline value
    /// this submission signals when done.
    pub fn submit(&self, cmds: &[usize], wait: &[(u64, u64)], signal: &[u64]) -> u64 {
        let _q = self.queue_lock.lock().unwrap();
        let value = self.submitted.fetch_add(1, AcqRel) + 1;
        let cbs: Vec<CommandBufferSubmitInfo> = cmds.iter().map(|&c| CommandBufferSubmitInfo { command_buffer: c, ..Default::default() }).collect();
        let waits: Vec<SemaphoreSubmitInfo> = wait.iter().map(|&(s, stage)| SemaphoreSubmitInfo { semaphore: s, stage_mask: stage, ..Default::default() }).collect();
        let mut sigs: Vec<SemaphoreSubmitInfo> = signal.iter().map(|&s| SemaphoreSubmitInfo { semaphore: s, stage_mask: STAGE_ALL_COMMANDS, ..Default::default() }).collect();
        sigs.push(SemaphoreSubmitInfo { semaphore: self.timeline, value, stage_mask: STAGE_ALL_COMMANDS, ..Default::default() });
        let si = SubmitInfo2 {
            wait_semaphore_info_count: waits.len() as u32,
            p_wait_semaphore_infos: waits.as_ptr(),
            command_buffer_info_count: cbs.len() as u32,
            p_command_buffer_infos: cbs.as_ptr(),
            signal_semaphore_info_count: sigs.len() as u32,
            p_signal_semaphore_infos: sigs.as_ptr(),
            ..Default::default()
        };
        let r = call!(self.f, queue_submit2(self.queue, 1, &si, 0));
        if r != 0 {
            panic!("starlight-rt: vkQueueSubmit2 failed ({}) — device lost?", r as i32);
        }
        drop(_q);
        self.wake.notify_all();
        value
    }

    /// Runs `f` with the queue lock held (vkQueuePresentKHR shares the queue).
    pub fn with_queue<R>(&self, f: impl FnOnce(usize) -> R) -> R {
        let _q = self.queue_lock.lock().unwrap();
        f(self.queue)
    }

    /// The queue `pacer` presents on: its own, else the shared one.
    pub fn with_paced_queue<R>(&self, f: impl FnOnce(usize) -> R) -> R {
        let Some((queue, lock)) = &self.paced else { return self.with_queue(f) };
        let _q = lock.lock().unwrap();
        f(*queue)
    }

    /// Submits a command buffer of `pacer`; semaphores with their values (0 for binary ones).
    pub fn submit_paced(&self, cmd: usize, wait: &[(u64, u64)], signal: &[(u64, u64)]) {
        let list = |l: &[(u64, u64)]| -> Vec<SemaphoreSubmitInfo> { l.iter().map(|&(semaphore, value)| SemaphoreSubmitInfo { semaphore, value, stage_mask: STAGE_ALL_COMMANDS, ..Default::default() }).collect() };
        let (waits, signals) = (list(wait), list(signal));
        let cb = CommandBufferSubmitInfo { command_buffer: cmd, ..Default::default() };
        let si = SubmitInfo2 { wait_semaphore_info_count: waits.len() as u32, p_wait_semaphore_infos: waits.as_ptr(), command_buffer_info_count: 1, p_command_buffer_infos: &cb,
                               signal_semaphore_info_count: signals.len() as u32, p_signal_semaphore_infos: signals.as_ptr(), ..Default::default() };
        let r = self.with_paced_queue(|q| call!(self.f, queue_submit2(q, 1, &si, 0)));
        if r != 0 {
            panic!("starlight-rt: vkQueueSubmit2 failed ({}) — device lost?", r as i32);
        }
    }

    pub fn timeline(&self) -> u64 {
        self.timeline
    }

    /// Waits until the GPU has nothing left to do, presents included.
    pub fn idle(&self) {
        let _q = self.queue_lock.lock().unwrap();
        let _p = self.paced.as_ref().map(|p| p.1.lock().unwrap());
        call!(self.f, device_wait_idle(self.device));
    }

    pub fn completed(&self) -> u64 {
        let mut v = 0;
        call!(self.f, get_semaphore_counter_value(self.device, self.timeline, &mut v));
        v
    }

    /// Waits for everything submitted so far.
    pub fn wait_submitted(&self) {
        self.wait(self.submitted.load(Acquire));
    }

    pub fn wait(&self, value: u64) {
        self.wait_for(value, u64::MAX);
    }
    /// The same for at most `ns`: 0 done, 2 (VK_TIMEOUT) not yet.
    fn wait_for(&self, value: u64, ns: u64) -> i32 {
        let wi = SemaphoreWaitInfo { semaphore_count: 1, p_semaphores: &self.timeline, p_values: &value, ..Default::default() };
        call!(self.f, wait_semaphores(self.device, &wi, ns)) as i32
    }

    /// Runs `f` on the completion thread once `value` has completed.
    pub fn after(&self, value: u64, f: Box<dyn FnOnce() + Send>) {
        self.waiting.lock().unwrap().entry(value).or_default().push(f);
        self.wake.notify_all();
    }

    /// Frees a Vulkan object Roblox released, once everything submitted so far has completed and every command
    /// buffer still being recorded (it may reference the object) has completed too.
    pub fn retire(&self, f: impl FnOnce(&Gpu) + Send + 'static) {
        let d = std::sync::Arc::new(Deferred(Mutex::new(Some(Box::new(f)))));
        for holders in self.open.lock().unwrap().values_mut() {
            holders.push(d.clone());
        }
        let value = self.submitted.load(Acquire);
        self.after(value, Box::new(move || drop(d)));
    }

    pub fn open_command_buffer(&self, id: usize) {
        self.open.lock().unwrap().insert(id, Vec::new());
    }
    /// At the command buffer's completion: releases what it was holding back.
    pub fn close_command_buffer(&self, id: usize) {
        let held = self.open.lock().unwrap().remove(&id);
        drop(held);
    }
}

/// Debug (`STARLIGHT_DEBUG_METAL`): before each step the GPU notes in host memory that it starts it, which names the step
/// that hangs. One lane per queue.
pub mod marks {
    use super::*;
    use std::collections::VecDeque;
    type Names = (u32, VecDeque<(u32, String)>);
    static NAMES: Mutex<Names> = Mutex::new((0, VecDeque::new()));
    /// The notes' buffer and its mapping; it stays for good.
    static NOTES: OnceLock<(u64, usize)> = OnceLock::new();
    pub const GAME: u64 = 0;
    pub const PACER: u64 = 4;

    /// Outside a render pass only.
    pub fn step(g: &Gpu, cmd: usize, lane: u64, name: impl FnOnce() -> String) {
        if !super::super::objects::debug() {
            return;
        }
        let notes = NOTES.get_or_init(|| {
            let b = std::mem::ManuallyDrop::new(super::super::objects::make_buffer(g, 64, 0x2, true));
            (b.buf, b.ptr as usize)
        });
        let id = {
            let mut n = NAMES.lock().unwrap();
            n.0 = n.0.wrapping_add(1);
            let id = n.0;
            n.1.push_back((id, name()));
            if n.1.len() > 20_000 {
                n.1.pop_front();
            }
            id
        };
        super::super::encode::global_barrier(g, cmd); // everything before is done
        call!(g.f, cmd_fill_buffer(cmd, notes.0, lane, 4, id));
        super::super::encode::global_barrier(g, cmd);
    }

    pub fn last() -> String {
        let Some(notes) = NOTES.get() else { return "STARLIGHT_DEBUG_METAL=1 names the step.".into() };
        let names = NAMES.lock().unwrap();
        let name = |lane: u64| {
            let id = unsafe { ((notes.1 + lane as usize) as *const u32).read_volatile() };
            names.1.iter().find(|n| n.0 == id).map_or("none".into(), |n| format!("{} (#{id} of {})", n.1, names.0))
        };
        format!("Last step it started: {}; for the window: {}", name(GAME), name(PACER))
    }
}

fn completion_thread() {
    // Completed handlers are guest blocks: this host thread needs guest thread state (%gs).
    crate::shims::pthread::adopt_current();
    let g = gpu();
    loop {
        let next = {
            let mut w = g.waiting.lock().unwrap();
            loop {
                match w.keys().next().copied() {
                    Some(v) if v <= g.submitted.load(Acquire) => break v,
                    _ => w = g.wake.wait(w).unwrap(),
                }
            }
        };
        // No job takes seconds: the GPU hangs. Nothing can be saved then, but the log should say where.
        let mut told = false;
        while g.wait_for(next, 5_000_000_000) == 2 {
            if !std::mem::replace(&mut told, true) {
                eprintln!("starlight-rt: the GPU has stopped: job {next} is not done after 5 s. {}", marks::last());
            }
        }
        let done = g.completed();
        let ready: Vec<Box<dyn FnOnce() + Send>> = {
            let mut w = g.waiting.lock().unwrap();
            let later = w.split_off(&(done + 1));
            std::mem::replace(&mut *w, later).into_values().flatten().collect()
        };
        for f in ready {
            f();
        }
    }
}

fn in_main_memory(mem: &PhysicalDeviceMemoryProperties, bits: u32) -> bool {
    let main = mem.memory_heaps[..mem.memory_heap_count as usize].iter().filter(|h| h.flags & 1 != 0).map(|h| h.size).max();
    mem.memory_types[..mem.memory_type_count as usize].iter().enumerate()
        .any(|(i, t)| bits & (1 << i) != 0 && Some(mem.memory_heaps[t.heap_index as usize].size) == main)
}

pub const MEMORY_DEVICE_LOCAL: u32 = 1;
pub const MEMORY_HOST_VISIBLE: u32 = 2;
pub const MEMORY_HOST_COHERENT: u32 = 4;
pub const STAGE_ALL_COMMANDS: u64 = 0x10000;
pub const ACCESS_MEMORY_READ: u64 = 0x8000;
pub const ACCESS_MEMORY_WRITE: u64 = 0x10000;

pub fn null<T>() -> *const T {
    std::ptr::null()
}
pub fn void<T>(p: &T) -> *const c_void {
    (p as *const T).cast()
}

#[cfg(test)]
mod tests {
    #[test]
    fn gpu_choice() {
        let list = [("iGPU".to_owned(), false, 1), ("Card".to_owned(), true, 2), ("Card (2)".to_owned(), true, 3)];
        assert_eq!(["", "iGPU", "Card (2)", "gone"].map(|c| super::pick(&list, c)), [Some(2), Some(1), Some(3), Some(2)]);
        assert_eq!((super::pick(&list[..1], ""), super::pick(&[], "Card")), (Some(1), None));
    }

    #[test]
    fn host_copy_only_in_main_memory() {
        // Types as NVIDIA lists them: neither, video memory, RAM, cached RAM, video memory the CPU reaches (in heap `window`).
        let layout = |heaps: &[(u64, u32)], window: u32| {
            let mut m = super::PhysicalDeviceMemoryProperties { memory_type_count: 5, memory_heap_count: heaps.len() as u32, ..unsafe { std::mem::zeroed() } };
            for (i, &(size, flags)) in heaps.iter().enumerate() {
                m.memory_heaps[i] = super::MemoryHeap { size, flags };
            }
            for (i, (property_flags, heap_index)) in [(0, 1), (1, 0), (6, 1), (14, 1), (7, window)].into_iter().enumerate() {
                m.memory_types[i] = super::MemoryType { property_flags, heap_index };
            }
            m
        };
        let small = layout(&[(4 << 30, 1), (16 << 30, 0), (246 << 20, 1)], 2);
        let resizable = layout(&[(16 << 30, 1), (12 << 30, 0)], 0);
        let ok = super::in_main_memory;
        assert_eq!([ok(&small, 0), ok(&small, 1 << 4), ok(&small, 1 << 2), ok(&small, 1 << 1)], [false, false, false, true]);
        assert_eq!([ok(&resizable, 0), ok(&resizable, 1 << 4)], [false, true]);
    }
}

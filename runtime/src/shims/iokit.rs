//! IOKit with no devices: HID managers open and match nothing, service lookups find nothing,
//! and registry entries have no properties. Keyboard and mouse come through AppKit events,
//! gamepads through GameController (`appkit/gamepad.rs`).

use crate::objc::*;
use std::ffi::c_void;

const SUCCESS: i32 = 0;
const NOT_FOUND: i32 = 0xE000_02F0_u32 as i32;
const NO_DEVICE: i32 = 0xE000_02C0_u32 as i32;

fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap())
}

extern "C" fn hid_manager_create(_alloc: usize, _options: u32) -> Id {
    new_of("NSObject")
}
extern "C" fn ignore(_a: usize, _b: usize, _c: usize) {}
extern "C" fn ok(_a: usize, _b: usize) -> i32 {
    SUCCESS
}
/// UCKeyTranslate (CoreServices): without layout data (TISCopyCurrentKeyboardInputSource gives
/// none) report paramErr and an empty string, so callers fall back to their own key names.
extern "C" fn uc_key_translate(_layout: usize, _code: u16, _action: u16, _mods: u32, _kbd: u32, _opts: u32, dead: *mut u32, _max: usize, len: *mut usize, _out: *mut u16) -> i32 {
    unsafe {
        if !dead.is_null() {
            *dead = 0;
        }
        if !len.is_null() {
            *len = 0;
        }
    }
    -50
}
/// IOServiceGetMatchingService: no service matches (IO_OBJECT_NULL).
extern "C" fn null2(_a: usize, _b: usize) -> usize {
    0
}
extern "C" fn null(_a: usize) -> usize {
    0
}
/// IOServiceMatching: a matching dictionary the caller hands back (and that is consumed).
extern "C" fn service_matching(_name: *const c_void) -> Id {
    crate::objc::collections::dictionary_from(&[], "NSMutableDictionary")
}
extern "C" fn get_matching_services(_port: u32, matching: Id, iter: *mut u32) -> i32 {
    release(matching);
    unsafe { *iter = 0 };
    SUCCESS
}
extern "C" fn add_matching_notification(_port: usize, _kind: usize, matching: Id, _cb: usize, _refcon: usize, iter: *mut u32) -> i32 {
    release(matching);
    unsafe { *iter = 0 };
    SUCCESS
}
extern "C" fn iterator_is_valid(_iter: u32) -> u32 {
    1
}
extern "C" fn object_is_equal(a: u32, b: u32) -> u32 {
    (a == b) as u32
}
extern "C" fn notification_port_create(_port: u32) -> usize {
    static PORT: u64 = 0;
    &PORT as *const u64 as usize
}
/// The display's framebuffer service (what CGDisplayIOServicePort returns). Its one property,
/// IOFBMemorySize, is how Roblox learns the video memory size: without it Roblox assumed
/// 64 MB, which cut its texture budget and graphics features on a 16 GB GPU.
pub const DISPLAY_SERVICE: u32 = 0x5354_4c44;

/// Video memory in bytes: STARLIGHT_VRAM_MB, else with Metal that of the GPU in use, else what the driver reports (NVIDIA's
/// GL_NVX_gpu_memory_info on the current context; amdgpu's sysfs total), else 4 GiB.
pub fn vram_bytes() -> i64 {
    static FOUND: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    if let Some(&v) = FOUND.get() {
        return v;
    }
    if let Some(mb) = std::env::var("STARLIGHT_VRAM_MB").ok().and_then(|v| v.parse::<i64>().ok()).filter(|&v| v > 0) {
        return *FOUND.get_or_init(|| mb << 20);
    }
    if crate::metal::enabled() {
        return *FOUND.get_or_init(|| crate::metal::gpu::gpu().vram() as i64);
    }
    // GL_GPU_MEMORY_INFO_DEDICATED_VIDMEM_NVX, in KiB; needs a current context (Roblox asks
    // right after creating its own). glGetError clears the error if the extension is absent.
    if let (Some(get), Some(err)) = (crate::appkit::gl::gl_symbol("glGetIntegerv"), crate::appkit::gl::gl_symbol("glGetError")) {
        let get: extern "C" fn(u32, *mut i32) = unsafe { std::mem::transmute(get) };
        let err: extern "C" fn() -> u32 = unsafe { std::mem::transmute(err) };
        let mut kib = 0;
        get(0x9047, &mut kib);
        if err() == 0 && kib > 0 {
            return *FOUND.get_or_init(|| i64::from(kib) << 10);
        }
    }
    let sysfs = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().find_map(|e| {
        std::fs::read_to_string(e.path().join("device/mem_info_vram_total")).ok()?.trim().parse::<i64>().ok().filter(|&v| v > 0)
    });
    match sysfs {
        Some(v) => *FOUND.get_or_init(|| v),
        None => 4 << 30, // not cached: a later call with a GL context may do better
    }
}
fn registry_value(entry: u32, key: &str) -> Option<Id> {
    (entry == DISPLAY_SERVICE && key == "IOFBMemorySize").then(|| crate::objc::collections::number(crate::objc::collections::Num::Int(vram_bytes())))
}
/// IORegistryEntryCreateCFProperty: a +1 CFTypeRef, or NULL.
extern "C" fn registry_property(entry: u32, key: Id, _alloc: usize, _options: u32) -> Id {
    if key == 0 {
        return 0;
    }
    registry_value(entry, &crate::objc::foundation::string(key)).unwrap_or(0)
}
extern "C" fn registry_properties(entry: u32, props: *mut usize, _alloc: usize, _options: u32) -> i32 {
    if entry == DISPLAY_SERVICE {
        let size = registry_value(entry, "IOFBMemorySize").unwrap_or(0);
        let key = crate::objc::foundation::nsstring("IOFBMemorySize");
        let d = crate::objc::collections::dictionary_from(&[(key, size)], "NSMutableDictionary");
        release(key);
        release(size);
        unsafe { *props = d };
        return SUCCESS;
    }
    unsafe { *props = 0 };
    NOT_FOUND
}
extern "C" fn registry_parent(_entry: u32, _plane: *const c_void, parent: *mut u32) -> i32 {
    unsafe { *parent = 0 };
    NO_DEVICE
}

/// A desktop: no batteries or UPS.
extern "C" fn ps_null(_a: usize) -> usize {
    0
}
/// IOPSGetTimeRemainingEstimate: kIOPSTimeRemainingUnlimited (on external power).
extern "C" fn ps_time_remaining() -> f64 {
    -2.0
}
extern "C" fn sc_create(_alloc: usize, _name: usize, _a: usize, _b: usize) -> Id {
    new_of("NSObject")
}
extern "C" fn sc_null(_a: usize, _b: usize) -> usize {
    0
}
macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_IOHIDManagerCreate" => hid_manager_create, "_IOHIDManagerOpen" => ok, "_IOHIDManagerClose" => ok,
        "_IOHIDManagerCopyDevices" => null, "_IOHIDManagerSetDeviceMatching" => ignore,
        "_IOHIDManagerSetDeviceMatchingMultiple" => ignore, "_IOHIDManagerRegisterDeviceMatchingCallback" => ignore,
        "_IOHIDManagerRegisterDeviceRemovalCallback" => ignore, "_IOHIDManagerScheduleWithRunLoop" => ignore,
        "_IOHIDManagerUnscheduleFromRunLoop" => ignore,
        "_IOServiceMatching" => service_matching, "_IOServiceGetMatchingServices" => get_matching_services,
        "_IOServiceGetMatchingService" => null2, "_UCKeyTranslate" => uc_key_translate,
        "_IOServiceAddMatchingNotification" => add_matching_notification, "_IOIteratorNext" => null,
        "_IOIteratorIsValid" => iterator_is_valid, "_IOObjectRelease" => ok, "_IOObjectRetain" => ok,
        "_IOObjectIsEqualTo" => object_is_equal, "_IONotificationPortCreate" => notification_port_create,
        "_IONotificationPortDestroy" => ignore, "_IONotificationPortGetMachPort" => null,
        "_IODispatchCalloutFromMessage" => ignore, "_IORegistryEntryCreateCFProperties" => registry_properties,
        "_IORegistryEntryCreateCFProperty" => registry_property,
        "_IORegistryEntryGetParentEntry" => registry_parent,
        "_IOPSCopyPowerSourcesInfo" => ps_null, "_IOPSCopyPowerSourcesList" => ps_null,
        "_IOPSNotificationCreateRunLoopSource" => ps_null, "_IOPSGetTimeRemainingEstimate" => ps_time_remaining,
        "_SCPreferencesCreate" => sc_create, "_SCPreferencesGetValue" => sc_null,
        "_SCDynamicStoreCreate" => sc_create, "_SCDynamicStoreCopyValue" => sc_null,
        "_MTLCreateSystemDefaultDevice" => ps_null, "_MTLCopyAllDevices" => ps_null,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn display_reports_video_memory() {
        crate::objc::foundation::init();
        // SAFETY of the env change: only this test reads STARLIGHT_VRAM_MB.
        unsafe { std::env::set_var("STARLIGHT_VRAM_MB", "16384") };
        let key = crate::objc::foundation::nsstring("IOFBMemorySize");
        let n = super::registry_property(super::DISPLAY_SERVICE, key, 0, 0);
        assert_ne!(n, 0);
        assert_eq!(crate::objc::collections::num(n).into_f64() as i64, 16384 << 20);
        assert_eq!(super::registry_property(1, key, 0, 0), 0, "other services have no properties");
    }
}

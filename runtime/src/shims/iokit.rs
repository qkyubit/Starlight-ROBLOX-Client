//! IOKit and GameController with no devices: HID managers open and match nothing, service
//! lookups find nothing, registry entries have no properties, and GCController lists no
//! controllers. Keyboard and mouse come through AppKit events instead.
// ponytail: no gamepads; map SDL3 gamepads onto GCController (extendedGamepad) when needed.

use crate::objc::collections::array;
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
extern "C" fn registry_properties(_entry: u32, props: *mut usize, _alloc: usize, _options: u32) -> i32 {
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
extern "C" fn gc_controllers(_cls: Id, _: Sel) -> Id {
    autorelease(array(Vec::new()))
}
extern "C" fn gc_ignore1(_cls: Id, _: Sel, _a: usize) {}
extern "C" fn gc_ignore0(_cls: Id, _: Sel) {}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    define_class(
        "GCController",
        class_named("NSObject"),
        8,
        &[],
        m! { "controllers" => gc_controllers, "startWirelessControllerDiscoveryWithCompletionHandler:" => gc_ignore1,
             "stopWirelessControllerDiscovery" => gc_ignore0, "setShouldMonitorBackgroundEvents:" => gc_ignore1 },
    );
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
        "_IOServiceAddMatchingNotification" => add_matching_notification, "_IOIteratorNext" => null,
        "_IOIteratorIsValid" => iterator_is_valid, "_IOObjectRelease" => ok, "_IOObjectRetain" => ok,
        "_IOObjectIsEqualTo" => object_is_equal, "_IONotificationPortCreate" => notification_port_create,
        "_IONotificationPortDestroy" => ignore, "_IONotificationPortGetMachPort" => null,
        "_IODispatchCalloutFromMessage" => ignore, "_IORegistryEntryCreateCFProperties" => registry_properties,
        "_IORegistryEntryGetParentEntry" => registry_parent,
        "_IOPSCopyPowerSourcesInfo" => ps_null, "_IOPSCopyPowerSourcesList" => ps_null,
        "_IOPSNotificationCreateRunLoopSource" => ps_null, "_IOPSGetTimeRemainingEstimate" => ps_time_remaining,
        "_SCPreferencesCreate" => sc_create, "_SCPreferencesGetValue" => sc_null,
        "_SCDynamicStoreCreate" => sc_create, "_SCDynamicStoreCopyValue" => sc_null,
        "_MTLCreateSystemDefaultDevice" => ps_null, "_MTLCopyAllDevices" => ps_null,
    }
}

//! Metal on Vulkan (milestone 7). Off unless `STARLIGHT_METAL=1`: without a device Roblox stays on its GL path.
//! Shaders come pre-translated by `air2spv` (shaders.rs); see docs/ROADMAP.md "Resume here".

pub mod dlss;
pub mod effects;
mod encode;
mod format;
pub mod framegen;
pub mod fsr3;
mod fsr3gen;
pub mod motion;
pub mod gpu;
pub mod child;
mod layer;
mod objects;
mod overlay;
mod pacer;
mod pipeline;
mod shaders;
mod temporal;
mod upscale;
mod vres;
mod vk;
pub mod xess;

use crate::objc::*;

pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("STARLIGHT_METAL").is_ok_and(|v| v == "1"))
}

static DEVICE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

pub fn device() -> Id {
    *DEVICE.get_or_init(|| {
        gpu::gpu();
        fsr3::start();
        effects::start();
        framegen::start();
        create_instance(class_named("StarlightMTLDevice").unwrap())
    })
}
extern "C" fn device_imp(_: Id, _: Sel) -> Id {
    device()
}

extern "C" fn mtl_create_system_default_device() -> Id {
    if !enabled() {
        return 0;
    }
    retain(device())
}

extern "C" fn mtl_copy_all_devices() -> Id {
    let list: Vec<Id> = if enabled() { vec![device()] } else { Vec::new() };
    retain(crate::objc::collections::array(list))
}

pub fn install() {
    if !enabled() {
        return;
    }
    let object = class_named("NSObject");
    objects::register_classes();
    pipeline::register_classes();
    encode::register_classes();
    layer::register_classes(object);
    layer::register_display_link(object);
}

/// For the self-tests: Metal without a window, with these environment variables set.
fn headless(vars: &[&std::ffi::CStr]) {
    unsafe {
        for k in vars.iter().chain(&[c"STARLIGHT_METAL"]) {
            libc::setenv(k.as_ptr(), c"1".as_ptr(), 1);
        }
        crate::appkit::sdl::SDL_SetHint(c"SDL_VIDEO_DRIVER".as_ptr(), c"offscreen".as_ptr());
        crate::appkit::sdl::SDL_Init(crate::appkit::sdl::INIT_VIDEO);
    }
    crate::shims::pthread::init_main_thread();
    crate::objc::foundation::init();
}

/// NSView setLayer: hands us the view a CAMetalLayer belongs to (its drawables present into that view's window).
pub fn layer_attached(layer: Id, view: Id) {
    if enabled() && layer != 0 && class_name(isa(layer)) == "CAMetalLayer" {
        layer::attach(layer, view);
    }
}

/// The view of a layer is gone.
pub fn layer_detached(layer: Id) {
    if enabled() && layer != 0 && class_name(isa(layer)) == "CAMetalLayer" {
        layer::attach(layer, 0);
    }
}
/// Desktop mode: SDL's window with this number is about to be destroyed.
pub fn window_going(window: u32) {
    if enabled() {
        layer::window_going(window);
    }
}
/// Desktop mode: the window has been painted, `follow` was called for the 3D views on it.
pub fn painted(window: u32) {
    if enabled() {
        layer::painted(window);
    }
}
/// Moves a 3D view's own surface to where the view is now; whether it shows through the window's picture.
pub fn follow(layer: Id, view: Id) -> bool {
    layer::follow(layer, view)
}
pub use layer::uncover;

/// Debug key (dev builds with `STARLIGHT_DEBUG_METAL`): cycles the upscaler (DLSS → FSR 1 → Roblox's own stretch).
/// Returns the new mode's name.
pub fn cycle_upscaler() -> &'static str {
    upscale::cycle()
}
/// Debug key: who makes frame generation's pictures (NVIDIA, FSR 3, nobody), to compare. None when it is not in use.
pub fn cycle_frame_generation() -> Option<&'static str> {
    framegen::enabled().then(framegen::cycle)
}
pub fn overlay_forget(slot: usize) {
    overlay::forget(slot);
}
pub fn debug() -> bool {
    objects::debug()
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![
        ("_MTLCreateSystemDefaultDevice", mtl_create_system_default_device as *const () as usize),
        ("_MTLCopyAllDevices", mtl_copy_all_devices as *const () as usize),
        ("_CAFrameRateRangeMake", layer::ca_frame_rate_range_make as *const () as usize),
    ]
}

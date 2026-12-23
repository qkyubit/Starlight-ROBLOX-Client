//! GameController on SDL3 gamepads. Each SDL gamepad becomes a GCController whose
//! extendedGamepad (also its physicalInputProfile) is a GCXboxGamepad, GCDualShockGamepad or
//! GCDualSenseGamepad holding GCControllerButtonInput / GCControllerAxisInput /
//! GCControllerDirectionPad elements. SDL gamepad events (main thread) update the elements and
//! call their valueChangedHandler blocks, as GameController does on its default handler queue
//! (the main queue); connects and disconnects post GCControllerDid(Dis)connectNotification.
//! Elements are keyed by Apple's names ("Button A", "Left Thumbstick X Axis"), which the GCInput...
//! constants hold (`apple_constant`, used by shims `constant`).
// ponytail: no haptics, light, battery or motion (all nil, which GameController allows); map
// controller.haptics onto SDL_RumbleGamepad if Roblox's HapticService is needed.

use super::*;
use crate::objc::collections::{array, dictionary_from};
use crate::objc::foundation::{block_copy, block_release};
use std::ffi::{c_int, c_void};

/// One GameController element. A direction pad keeps its parts: x axis, y axis, up, down, left, right.
#[derive(Default)]
struct Elem {
    value: f32,
    analog: bool,
    handler: Id,
    pressed_handler: Id,
    parts: [Id; 6],
    /// The direction pad an axis or direction button belongs to.
    owner: Id,
}

struct Profile {
    controller: Id,
    handler: Id,
    /// Elements by SDL button (0..=20); 0 where the pad has none.
    buttons: [Id; 21],
    sticks: [Id; 2],
    /// Raw SDL stick positions (x, y up), before the dead zone.
    raw: [[f32; 2]; 2],
    triggers: [Id; 2],
    dpad: Id,
    touchpad: Id,
    buttons_dict: Id,
    dpads_dict: Id,
    axes_dict: Id,
    elements_dict: Id,
}

struct Pad {
    sdl: usize,
    profile: Id,
    player: isize,
    paused: Id,
    name: String,
    category: &'static str,
}

/// Connected controllers: (SDL joystick id, GCController).
static PADS: Mutex<Vec<(u32, Id)>> = Mutex::new(Vec::new());

fn el(obj: Id) -> &'static mut Elem {
    state::<Elem>(obj).expect("GameController element without state")
}
fn element(class: &str, analog: bool) -> Id {
    let obj = new_of(class);
    set_state(obj, Elem { analog, ..Default::default() });
    obj
}
fn dpad(analog: bool) -> Id {
    let d = element("GCControllerDirectionPad", analog);
    let parts = [
        element("GCControllerAxisInput", analog),
        element("GCControllerAxisInput", analog),
        element("GCControllerButtonInput", analog),
        element("GCControllerButtonInput", analog),
        element("GCControllerButtonInput", analog),
        element("GCControllerButtonInput", analog),
    ];
    for p in parts {
        el(p).owner = d;
    }
    el(d).parts = parts;
    d
}

/// SDL gamepad buttons with the element names Apple's GCInput... constants hold.
const NAMED_BUTTONS: [(usize, &str); 11] = [
    (0, "Button A"),
    (1, "Button B"),
    (2, "Button X"),
    (3, "Button Y"),
    (4, "Button Options"),
    (5, "Button Home"),
    (6, "Button Menu"),
    (7, "Left Thumbstick Button"),
    (8, "Right Thumbstick Button"),
    (9, "Left Shoulder"),
    (10, "Right Shoulder"),
];

/// The value of Apple's GameController string constants (GCInputButtonA = "Button A", ...).
/// Element dictionaries are keyed by these; SDL also composes names such as
/// "Left Thumbstick X Axis" from them, so the values must be Apple's.
pub fn apple_constant(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "GCInputButtonA" => "Button A",
        "GCInputButtonB" => "Button B",
        "GCInputButtonX" => "Button X",
        "GCInputButtonY" => "Button Y",
        "GCInputButtonHome" => "Button Home",
        "GCInputButtonMenu" => "Button Menu",
        "GCInputButtonOptions" => "Button Options",
        "GCInputButtonShare" => "Button Share",
        "GCInputLeftShoulder" => "Left Shoulder",
        "GCInputRightShoulder" => "Right Shoulder",
        "GCInputLeftTrigger" => "Left Trigger",
        "GCInputRightTrigger" => "Right Trigger",
        "GCInputLeftThumbstick" => "Left Thumbstick",
        "GCInputRightThumbstick" => "Right Thumbstick",
        "GCInputLeftThumbstickButton" => "Left Thumbstick Button",
        "GCInputRightThumbstickButton" => "Right Thumbstick Button",
        "GCInputDirectionPad" => "Direction Pad",
        "GCInputDualShockTouchpadButton" => "Touchpad Button",
        "GCInputDualShockTouchpadOne" => "Touchpad 1",
        "GCInputDualShockTouchpadTwo" => "Touchpad 2",
        "GCInputXboxPaddleOne" => "Paddle 1",
        "GCInputXboxPaddleTwo" => "Paddle 2",
        "GCInputXboxPaddleThree" => "Paddle 3",
        "GCInputXboxPaddleFour" => "Paddle 4",
        "GCHapticsLocalityDefault" => "Default",
        "GCHapticsLocalityAll" => "All",
        "GCHapticsLocalityHandles" => "Handles",
        "GCHapticsLocalityLeftHandle" => "Left Handle",
        "GCHapticsLocalityRightHandle" => "Right Handle",
        "GCHapticsLocalityTriggers" => "Triggers",
        "GCHapticsLocalityLeftTrigger" => "Left Trigger",
        "GCHapticsLocalityRightTrigger" => "Right Trigger",
        _ => return None,
    })
}

fn make_profile(class: &str, controller: Id) -> Id {
    let p = new_of(class);
    let mut buttons = [0; 21];
    let mut named: Vec<(String, Id)> = Vec::new();
    for (b, name) in NAMED_BUTTONS {
        buttons[b] = element("GCControllerButtonInput", false);
        named.push((name.into(), buttons[b]));
    }
    let triggers = [element("GCControllerButtonInput", true), element("GCControllerButtonInput", true)];
    named.push(("Left Trigger".into(), triggers[0]));
    named.push(("Right Trigger".into(), triggers[1]));
    let mut touchpad = 0;
    if class != "GCXboxGamepad" {
        touchpad = element("GCControllerButtonInput", false);
        buttons[20] = touchpad;
        named.push(("Touchpad Button".into(), touchpad));
    }
    // The d-pad is digital; thumbsticks are analog.
    let (d, sticks) = (dpad(false), [dpad(true), dpad(true)]);
    let dpads = [("Direction Pad", d), ("Left Thumbstick", sticks[0]), ("Right Thumbstick", sticks[1])];
    // As in Apple's profiles, a direction pad's axes and direction buttons are elements of their
    // own ("Left Thumbstick X Axis", "Direction Pad Up", ...): SDL builds its axes from these.
    let (mut axes, mut all) = (Vec::new(), named.clone());
    for (name, pad) in dpads {
        let parts = el(pad).parts;
        all.push((name.into(), pad));
        for (suffix, part) in ["X Axis", "Y Axis", "Up", "Down", "Left", "Right"].iter().zip(parts) {
            let entry = (format!("{name} {suffix}"), part);
            if suffix.ends_with("Axis") { axes.push(entry.clone()) } else { named.push(entry.clone()) }
            all.push(entry);
        }
    }
    let dict = |list: &[(String, Id)]| dictionary_from(&list.iter().map(|(k, v)| (s(k), *v)).collect::<Vec<_>>(), "NSDictionary");
    let dpad_list: Vec<(String, Id)> = dpads.iter().map(|&(k, v)| (k.to_owned(), v)).collect();
    set_state(
        p,
        Profile {
            controller,
            handler: 0,
            buttons,
            sticks,
            raw: [[0.0; 2]; 2],
            triggers,
            dpad: d,
            touchpad,
            buttons_dict: dict(&named),
            dpads_dict: dict(&dpad_list),
            axes_dict: dict(&axes),
            elements_dict: dict(&all),
        },
    );
    p
}

// ---- handler calls ----------------------------------------------------------------------------

fn call_button(b: Id, was_pressed: bool) {
    let e = el(b);
    let (value, pressed) = (e.value, pressed(e));
    for h in [e.handler, if pressed != was_pressed { e.pressed_handler } else { 0 }] {
        if h != 0 {
            let f: extern "C" fn(Id, Id, f32, bool) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(h)) };
            f(h, b, value, pressed);
        }
    }
}
fn call_axis(a: Id) {
    let e = el(a);
    if e.handler != 0 {
        let f: extern "C" fn(Id, Id, f32) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(e.handler)) };
        f(e.handler, a, e.value);
    }
}
fn call_dpad(d: Id) {
    let e = el(d);
    if e.handler != 0 {
        let (x, y) = (el(e.parts[0]).value, el(e.parts[1]).value);
        let f: extern "C" fn(Id, Id, f32, f32) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(e.handler)) };
        f(e.handler, d, x, y);
    }
}
fn call_profile(p: Id, element: Id) {
    let h = state::<Profile>(p).map_or(0, |p| p.handler);
    if h != 0 {
        let f: extern "C" fn(Id, Id, Id) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(h)) };
        f(h, p, element);
    }
}
/// Radial stick dead zone, rescaled so values still start at 0 past it. GameController reports
/// a resting stick as exactly 0; raw SDL values drift a few percent, which made Roblox think the
/// pad was in use (gamepad UI) with nobody touching it. Its size is the user's (`STARLIGHT_DEAD_ZONE`, 0 to 0.9), else a tenth.
fn zone() -> f32 {
    static ZONE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *ZONE.get_or_init(|| std::env::var("STARLIGHT_DEAD_ZONE").ok().and_then(|v| v.parse().ok()).filter(|z| (0.0..=0.9).contains(z)).unwrap_or(0.1))
}
fn dead_zone(x: f32, y: f32, zone: f32) -> (f32, f32) {
    let r = (x * x + y * y).sqrt();
    if r <= zone {
        return (0.0, 0.0);
    }
    let scale = ((r - zone) / (1.0 - zone)).min(1.0) / r;
    (x * scale, y * scale)
}
fn pressed(e: &Elem) -> bool {
    e.value > if e.analog { 0.1 } else { 0.0 }
}

/// Sets a direction pad from x/y in -1..1 (y up), its direction buttons following, and calls
/// the handlers of whatever changed.
fn set_dpad(d: Id, x: f32, y: f32) {
    let parts = el(d).parts;
    let values = [x, y, y.max(0.0), (-y).max(0.0), (-x).max(0.0), x.max(0.0)];
    let mut changed = false;
    for (i, (&part, v)) in parts.iter().zip(values).enumerate() {
        let e = el(part);
        if e.value != v {
            let was = pressed(e);
            e.value = v;
            changed = true;
            if i < 2 { call_axis(part) } else { call_button(part, was) }
        }
    }
    if changed {
        call_dpad(d);
    }
}
fn set_button(b: Id, v: f32) -> bool {
    let e = el(b);
    if e.value == v {
        return false;
    }
    let was = pressed(e);
    e.value = v;
    call_button(b, was);
    true
}

// ---- SDL events -------------------------------------------------------------------------------

pub const EVENT_FIRST: u32 = 0x650;
pub const EVENT_LAST: u32 = 0x65F;

/// SDL gamepad events: AXIS_MOTION 0x650, BUTTON_DOWN 0x651, BUTTON_UP 0x652, ADDED 0x653, REMOVED 0x654.
pub fn handle(e: &sdl::Event) {
    let which = e.u32(16);
    match e.kind() {
        0x653 => connect(which),
        0x654 => disconnect(which),
        kind @ (0x650..=0x652) => {
            let Some(controller) = PADS.lock().unwrap().iter().find(|p| p.0 == which).map(|p| p.1) else { return };
            let Some(pad) = state::<Pad>(controller) else { return };
            let profile = pad.profile;
            let Some(p) = state::<Profile>(profile) else { return };
            if kind == 0x650 {
                let (axis, v) = (e.0[20], i16::from_le_bytes([e.0[24], e.0[25]]) as f32 / 32767.0);
                let v = v.clamp(-1.0, 1.0);
                match axis {
                    0..=3 => {
                        let i = axis as usize / 2;
                        p.raw[i][axis as usize % 2] = if axis % 2 == 0 { v } else { -v }; // SDL y grows downwards
                        let (x, y) = dead_zone(p.raw[i][0], p.raw[i][1], zone());
                        let stick = p.sticks[i];
                        let before = (el(el(stick).parts[0]).value, el(el(stick).parts[1]).value);
                        if before != (x, y) {
                            set_dpad(stick, x, y);
                            call_profile(profile, stick);
                        }
                    }
                    4 | 5 => {
                        let t = p.triggers[axis as usize - 4];
                        if set_button(t, v.max(0.0)) {
                            call_profile(profile, t);
                        }
                    }
                    _ => {}
                }
            } else {
                let (button, down) = (e.0[20] as usize, kind == 0x651);
                if (11..=14).contains(&button) {
                    let mut down_now = [false; 4];
                    for (i, d) in down_now.iter_mut().enumerate() {
                        *d = unsafe { sdl::SDL_GetGamepadButton(pad.sdl as *mut c_void, 11 + i as c_int) };
                    }
                    let [up, dn, left, right] = down_now.map(|b| b as i32 as f32);
                    set_dpad(p.dpad, right - left, up - dn);
                    call_profile(profile, p.dpad);
                } else if let Some(&b) = p.buttons.get(button).filter(|&&b| b != 0) {
                    if set_button(b, if down { 1.0 } else { 0.0 }) {
                        call_profile(profile, b);
                    }
                    // The legacy pause handler hears the menu button.
                    if button == 6 && down && pad.paused != 0 {
                        let f: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(pad.paused)) };
                        f(pad.paused, controller);
                    }
                }
            }
        }
        _ => {}
    }
}

fn connect(which: u32) {
    if PADS.lock().unwrap().iter().any(|p| p.0 == which) {
        return;
    }
    let gp = unsafe { sdl::SDL_OpenGamepad(which) };
    if gp.is_null() {
        eprintln!("starlight-rt: SDL_OpenGamepad: {}", sdl::error());
        return;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(sdl::SDL_GetGamepadName(gp)) }.to_string_lossy().into_owned();
    // SDL_GamepadType: PS4 5, PS5 6; everything else looks like an Xbox pad to the game.
    let (class, category) = match unsafe { sdl::SDL_GetGamepadType(gp) } {
        5 => ("GCDualShockGamepad", "DualShock 4"),
        6 => ("GCDualSenseGamepad", "DualSense"),
        _ => ("GCXboxGamepad", "Xbox One"),
    };
    let controller = new_of("GCController");
    let profile = make_profile(class, controller);
    set_state(controller, Pad { sdl: gp as usize, profile, player: -1, paused: 0, name, category });
    PADS.lock().unwrap().push((which, controller));
    eprintln!("starlight-rt: gamepad connected: {} ({category})", state::<Pad>(controller).unwrap().name);
    post("GCControllerDidConnectNotification", controller);
}
fn disconnect(which: u32) {
    let entry = {
        let mut pads = PADS.lock().unwrap();
        pads.iter().position(|p| p.0 == which).map(|i| pads.remove(i))
    };
    if let Some((_, controller)) = entry {
        post("GCControllerDidDisconnectNotification", controller);
        if let Some(pad) = state::<Pad>(controller) {
            unsafe { sdl::SDL_CloseGamepad(pad.sdl as *mut c_void) };
        }
        // ponytail: the controller and its elements stay allocated (the game may still hold them).
    }
}
fn post(name: &str, controller: Id) {
    let center = msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter"));
    msg_n(center, sel("postNotificationName:object:"), &[s(name), controller]);
}

// ---- methods ----------------------------------------------------------------------------------

fn store_block(slot: &mut Id, block: Id) {
    let old = std::mem::replace(slot, block_copy(block));
    if old != 0 {
        block_release(old);
    }
}

extern "C" fn gc_controllers(_cls: Id, _: Sel) -> Id {
    autorelease(array(PADS.lock().unwrap().iter().map(|p| p.1).collect()))
}
extern "C" fn gc_current(_cls: Id, _: Sel) -> Id {
    PADS.lock().unwrap().last().map_or(0, |p| p.1)
}
extern "C" fn gc_ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn gc_ignore0(_this: Id, _: Sel) {}
extern "C" fn gc_nil(_this: Id, _: Sel) -> Id {
    0
}
extern "C" fn gc_no(_this: Id, _: Sel) -> bool {
    false
}
extern "C" fn gc_self(this: Id, _: Sel) -> Id {
    this
}
fn pad(this: Id) -> &'static mut Pad {
    state::<Pad>(this).expect("GCController without state")
}
extern "C" fn gc_profile(this: Id, _: Sel) -> Id {
    pad(this).profile
}
extern "C" fn gc_vendor(this: Id, _: Sel) -> Id {
    s(&pad(this).name)
}
extern "C" fn gc_category(this: Id, _: Sel) -> Id {
    s(pad(this).category)
}
extern "C" fn gc_player(this: Id, _: Sel) -> isize {
    pad(this).player
}
extern "C" fn gc_set_player(this: Id, _: Sel, index: isize) {
    let p = pad(this);
    p.player = index;
    unsafe { sdl::SDL_SetGamepadPlayerIndex(p.sdl as *mut c_void, index as c_int) };
}
extern "C" fn gc_paused(this: Id, _: Sel) -> Id {
    pad(this).paused
}
extern "C" fn gc_set_paused(this: Id, _: Sel, block: Id) {
    store_block(&mut pad(this).paused, block);
}

fn prof(this: Id) -> &'static mut Profile {
    state::<Profile>(this).expect("gamepad profile without state")
}
macro_rules! getter {
    ($name:ident, $($path:tt)*) => {
        extern "C" fn $name(this: Id, _: Sel) -> Id {
            let p = prof(this);
            p.$($path)*
        }
    };
}
getter!(p_a, buttons[0]);
getter!(p_b, buttons[1]);
getter!(p_x, buttons[2]);
getter!(p_y, buttons[3]);
getter!(p_options, buttons[4]);
getter!(p_home, buttons[5]);
getter!(p_menu, buttons[6]);
getter!(p_lstick_button, buttons[7]);
getter!(p_rstick_button, buttons[8]);
getter!(p_lshoulder, buttons[9]);
getter!(p_rshoulder, buttons[10]);
getter!(p_ltrigger, triggers[0]);
getter!(p_rtrigger, triggers[1]);
getter!(p_lstick, sticks[0]);
getter!(p_rstick, sticks[1]);
getter!(p_dpad, dpad);
getter!(p_touchpad, touchpad);
getter!(p_controller, controller);
getter!(p_buttons, buttons_dict);
getter!(p_dpads, dpads_dict);
getter!(p_elements, elements_dict);
getter!(p_axes, axes_dict);
extern "C" fn p_handler(this: Id, _: Sel) -> Id {
    prof(this).handler
}
extern "C" fn p_set_handler(this: Id, _: Sel, block: Id) {
    store_block(&mut prof(this).handler, block);
}
extern "C" fn p_empty(_this: Id, _: Sel) -> Id {
    autorelease(dictionary_from(&[], "NSDictionary"))
}

extern "C" fn e_value(this: Id, _: Sel) -> f32 {
    el(this).value
}
extern "C" fn e_pressed(this: Id, _: Sel) -> bool {
    pressed(el(this))
}
extern "C" fn e_analog(this: Id, _: Sel) -> bool {
    el(this).analog
}
extern "C" fn e_handler(this: Id, _: Sel) -> Id {
    el(this).handler
}
extern "C" fn e_set_handler(this: Id, _: Sel, block: Id) {
    store_block(&mut el(this).handler, block);
}
extern "C" fn e_pressed_handler(this: Id, _: Sel) -> Id {
    el(this).pressed_handler
}
extern "C" fn e_set_pressed_handler(this: Id, _: Sel, block: Id) {
    store_block(&mut el(this).pressed_handler, block);
}
extern "C" fn e_collection(this: Id, _: Sel) -> Id {
    el(this).owner
}
macro_rules! part {
    ($name:ident, $i:expr) => {
        extern "C" fn $name(this: Id, _: Sel) -> Id {
            el(this).parts[$i]
        }
    };
}
part!(d_x, 0);
part!(d_y, 1);
part!(d_up, 2);
part!(d_down, 3);
part!(d_left, 4);
part!(d_right, 5);

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    let object = class_named("NSObject");
    let element = define_class("GCControllerElement", object, 8, m! {
        "isAnalog" => e_analog, "collection" => e_collection, "localizedName" => gc_nil, "sfSymbolsName" => gc_nil,
        "unmappedLocalizedName" => gc_nil, "isBoundToSystemGesture" => gc_no,
    }, &[]);
    define_class("GCControllerButtonInput", Some(element), 8, m! {
        "value" => e_value, "isPressed" => e_pressed, "isTouched" => e_pressed, "valueChangedHandler" => e_handler,
        "setValueChangedHandler:" => e_set_handler, "pressedChangedHandler" => e_pressed_handler,
        "setPressedChangedHandler:" => e_set_pressed_handler, "touchedChangedHandler" => gc_nil, "setTouchedChangedHandler:" => gc_ignore1,
    }, &[]);
    define_class("GCControllerAxisInput", Some(element), 8, m! {
        "value" => e_value, "valueChangedHandler" => e_handler, "setValueChangedHandler:" => e_set_handler,
    }, &[]);
    define_class("GCControllerDirectionPad", Some(element), 8, m! {
        "xAxis" => d_x, "yAxis" => d_y, "up" => d_up, "down" => d_down, "left" => d_left, "right" => d_right,
        "valueChangedHandler" => e_handler, "setValueChangedHandler:" => e_set_handler,
    }, &[]);
    let profile = define_class("GCPhysicalInputProfile", object, 8, m! {
        "buttons" => p_buttons, "dpads" => p_dpads, "elements" => p_elements, "axes" => p_axes, "touchpads" => p_empty,
        "device" => p_controller, "hasRemappedElements" => gc_no, "allButtons" => gc_nil,
    }, &[]);
    let extended = define_class("GCExtendedGamepad", Some(profile), 8, m! {
        "controller" => p_controller, "buttonA" => p_a, "buttonB" => p_b, "buttonX" => p_x, "buttonY" => p_y,
        "buttonOptions" => p_options, "buttonHome" => p_home, "buttonMenu" => p_menu,
        "leftThumbstickButton" => p_lstick_button, "rightThumbstickButton" => p_rstick_button,
        "leftShoulder" => p_lshoulder, "rightShoulder" => p_rshoulder, "leftTrigger" => p_ltrigger, "rightTrigger" => p_rtrigger,
        "leftThumbstick" => p_lstick, "rightThumbstick" => p_rstick, "dpad" => p_dpad,
        "valueChangedHandler" => p_handler, "setValueChangedHandler:" => p_set_handler,
    }, &[]);
    define_class("GCXboxGamepad", Some(extended), 8, m! {
        "paddleButton1" => gc_nil, "paddleButton2" => gc_nil, "paddleButton3" => gc_nil, "paddleButton4" => gc_nil,
        "buttonShare" => gc_nil,
    }, &[]);
    let dualshock = define_class("GCDualShockGamepad", Some(extended), 8, m! {
        "touchpadButton" => p_touchpad, "touchpadPrimary" => gc_nil, "touchpadSecondary" => gc_nil,
    }, &[]);
    define_class("GCDualSenseGamepad", Some(dualshock), 8, m! {
        "leftTrigger" => p_ltrigger, "rightTrigger" => p_rtrigger,
    }, &[]);
    define_class("GCMicroGamepad", Some(profile), 8, &[], &[]);
    define_class("GCController", object, 8, m! {
        "extendedGamepad" => gc_profile, "physicalInputProfile" => gc_profile, "microGamepad" => gc_nil, "gamepad" => gc_nil,
        "motion" => gc_nil, "haptics" => gc_nil, "light" => gc_nil, "battery" => gc_nil, "vendorName" => gc_vendor,
        "productCategory" => gc_category, "playerIndex" => gc_player, "setPlayerIndex:" => gc_set_player,
        "controllerPausedHandler" => gc_paused, "setControllerPausedHandler:" => gc_set_paused,
        "isAttachedToDevice" => gc_no, "isSnapshot" => gc_no, "handlerQueue" => gc_nil, "setHandlerQueue:" => gc_ignore1,
        "capture" => gc_self,
    }, m! {
        "controllers" => gc_controllers, "current" => gc_current, "supportsHIDDevice:" => gc_no,
        "startWirelessControllerDiscoveryWithCompletionHandler:" => gc_ignore1,
        "stopWirelessControllerDiscovery" => gc_ignore0, "setShouldMonitorBackgroundEvents:" => gc_ignore1,
        "shouldMonitorBackgroundEvents" => gc_no,
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn stick_dead_zone() {
        assert_eq!(super::dead_zone(0.03, -0.05, 0.1), (0.0, 0.0));
        let (x, y) = super::dead_zone(1.0, 0.0, 0.1);
        assert!((x - 1.0).abs() < 1e-6 && y == 0.0);
        let (x, _) = super::dead_zone(0.55, 0.0, 0.1);
        assert!((x - 0.5).abs() < 1e-6, "rescaled past the dead zone");
        assert_eq!((super::dead_zone(0.0, 0.0, 0.0), super::dead_zone(0.25, 0.0, 0.0), super::dead_zone(0.0, 0.3, 0.4)), ((0.0, 0.0), (0.25, 0.0), (0.0, 0.0)), "the user's size, none included");
    }
}

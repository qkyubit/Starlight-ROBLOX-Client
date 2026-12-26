//! AppKit that Qt's cocoa plugin needs (Roblox Studio): menus as plain data, colours, display details.
//! Simple properties go through `reflect::get`/`set`, where the selector names the property.

use super::*;
use crate::objc::reflect::{get, set, set_object};

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

// ---- menus ----

struct Menu(Vec<Id>);

fn menu(this: Id) -> &'static mut Vec<Id> {
    if state::<Menu>(this).is_none() {
        set_state(this, Menu(Vec::new()));
    }
    &mut state::<Menu>(this).unwrap().0
}
extern "C" fn menu_init(this: Id, _: Sel, title: Id) -> Id {
    set_object(this, sel("title"), title);
    this
}
extern "C" fn menu_items(this: Id, _: Sel) -> Id {
    autorelease(array(menu(this).clone()))
}
extern "C" fn menu_insert(this: Id, _: Sel, item: Id, at: usize) {
    let items = menu(this);
    items.insert(at.min(items.len()), retain(item));
    set(item, sel("menu"), this);
}
extern "C" fn menu_add(this: Id, cmd: Sel, item: Id) {
    menu_insert(this, cmd, item, usize::MAX);
}
extern "C" fn menu_add_new(this: Id, cmd: Sel, title: Id, action: Sel, key: Id) -> Id {
    let item = item_init(new_of("NSMenuItem"), cmd, title, action, key);
    menu_add(this, cmd, item);
    autorelease(item)
}
extern "C" fn menu_remove_at(this: Id, _: Sel, at: usize) {
    if at < menu(this).len() {
        let item = menu(this).remove(at);
        set(item, sel("menu"), 0);
        release(item);
    }
}
extern "C" fn menu_remove(this: Id, cmd: Sel, item: Id) {
    menu_remove_at(this, cmd, menu_index(this, cmd, item) as usize);
}
extern "C" fn menu_clear(this: Id, cmd: Sel) {
    while !menu(this).is_empty() {
        menu_remove_at(this, cmd, 0);
    }
}
extern "C" fn menu_count(this: Id, _: Sel) -> usize {
    menu(this).len()
}
extern "C" fn menu_at(this: Id, _: Sel, at: usize) -> Id {
    menu(this).get(at).copied().unwrap_or(0)
}
/// -1 (NSMenu's "none") when it is not there.
extern "C" fn menu_index(this: Id, _: Sel, item: Id) -> isize {
    menu(this).iter().position(|&i| i == item).map_or(-1, |i| i as isize)
}
extern "C" fn menu_index_of_submenu(this: Id, _: Sel, submenu: Id) -> isize {
    menu(this).iter().position(|&i| get(i, sel("submenu")) == submenu).map_or(-1, |i| i as isize)
}
extern "C" fn menu_tagged(this: Id, _: Sel, tag: usize) -> Id {
    menu(this).iter().copied().find(|&i| get(i, sel("tag")) == tag).unwrap_or(0)
}
extern "C" fn menu_titled(this: Id, _: Sel, title: Id) -> Id {
    let want = string(title);
    menu(this).iter().copied().find(|&i| get(i, sel("title")) != 0 && string(get(i, sel("title"))) == want).unwrap_or(0)
}
extern "C" fn item_init(this: Id, _: Sel, title: Id, action: Sel, key: Id) -> Id {
    set_object(this, sel("title"), title);
    set_object(this, sel("keyEquivalent"), key);
    set(this, sel("action"), action);
    set(this, sel("enabled"), 1);
    this
}
/// Made through the class it is asked of: Qt has its own.
extern "C" fn item_plain_init(this: Id, cmd: Sel) -> Id {
    item_init(this, cmd, 0, 0, 0)
}
extern "C" fn item_separator(cls: Id, _: Sel) -> Id {
    let item = msg0(msg0(cls, sel("alloc")), sel("init"));
    set(item, sel("separatorItem"), 1);
    autorelease(item)
}
extern "C" fn item_has_submenu(this: Id, _: Sel) -> bool {
    get(this, sel("submenu")) != 0
}
extern "C" fn item_set_submenu(this: Id, cmd: Sel, submenu: Id) {
    set_object(this, cmd, submenu);
    if submenu != 0 {
        set(submenu, sel("supermenu"), get(this, sel("menu")));
    }
}

// ---- colours ----

struct Color([f64; 4]);

pub fn color(rgba: [f64; 4]) -> Id {
    let c = new_of("NSColor");
    set_state(c, Color(rgba));
    autorelease(c)
}
pub fn rgba(this: Id) -> [f64; 4] {
    state::<Color>(this).map_or([0.0, 0.0, 0.0, 1.0], |c| c.0)
}
extern "C" fn color_rgba(_cls: Id, _: Sel, r: f64, g: f64, b: f64, a: f64) -> Id {
    color([r, g, b, a])
}
extern "C" fn color_white(_cls: Id, _: Sel, w: f64, a: f64) -> Id {
    color([w, w, w, a])
}
/// macOS's named colours: grey levels for the light and the dark theme, else fixed.
extern "C" fn color_named(_cls: Id, cmd: Sel) -> Id {
    let grey = |light: f64, dark: f64, a: f64| {
        let w = if dark_mode() { dark } else { light };
        color([w, w, w, a])
    };
    match sel_name(cmd).as_ref() {
        "clearColor" => color([0.0; 4]),
        "blackColor" => color([0.0, 0.0, 0.0, 1.0]),
        "whiteColor" | "alternateSelectedControlTextColor" | "selectedMenuItemTextColor" => color([1.0; 4]),
        "magentaColor" => color([1.0, 0.0, 1.0, 1.0]),
        "darkGrayColor" => color([0.33, 0.33, 0.33, 1.0]),
        "linkColor" => color(if dark_mode() { [0.25, 0.61, 1.0, 1.0] } else { [0.0, 0.41, 0.85, 1.0] }),
        "selectedContentBackgroundColor" | "alternateSelectedControlColor" | "keyboardFocusIndicatorColor" => color([0.0, 0.35, 0.82, 1.0]),
        "selectedControlColor" | "selectedTextBackgroundColor" => color(if dark_mode() { [0.25, 0.39, 0.55, 1.0] } else { [0.70, 0.84, 1.0, 1.0] }),
        "windowBackgroundColor" | "controlColor" | "unemphasizedSelectedContentBackgroundColor" | "unemphasizedSelectedTextBackgroundColor" => grey(0.93, 0.20, 1.0),
        "controlBackgroundColor" | "textBackgroundColor" => grey(1.0, 0.12, 1.0),
        "gridColor" | "separatorColor" | "shadowColor" => grey(0.80, 0.10, 1.0),
        "secondaryLabelColor" => grey(0.0, 1.0, 0.55),
        "tertiaryLabelColor" | "quaternaryLabelColor" | "disabledControlTextColor" => grey(0.0, 1.0, 0.25),
        _ => grey(0.0, 1.0, 0.85), // text of every kind
    }
}
extern "C" fn color_alternating(cls: Id, _: Sel) -> Id {
    let base = color_named(cls, sel("controlBackgroundColor"));
    let w = rgba(base)[0];
    autorelease(array(vec![base, color([w * 0.96, w * 0.96, w * 0.96, 1.0])]))
}
extern "C" fn color_self(this: Id, _: Sel, _space: usize) -> Id {
    this
}
/// All of ours are plain components (type 0): no pattern (1), no catalogue (2).
extern "C" fn color_of_type(this: Id, _: Sel, kind: isize) -> Id {
    if kind == 0 { this } else { 0 }
}
extern "C" fn color_in_space_named(this: Id, _: Sel, name: Id) -> Id {
    if string(name).contains("Pattern") { 0 } else { this }
}
extern "C" fn color_get_rgba(this: Id, _: Sel, r: *mut f64, g: *mut f64, b: *mut f64, a: *mut f64) {
    for (p, v) in [r, g, b, a].into_iter().zip(rgba(this)) {
        if !p.is_null() {
            unsafe { *p = v };
        }
    }
}
extern "C" fn color_get_white(this: Id, _: Sel, w: *mut f64, a: *mut f64) {
    let [r, g, b, alpha] = rgba(this);
    unsafe {
        *w = 0.299 * r + 0.587 * g + 0.114 * b;
        *a = alpha;
    }
}
extern "C" fn color_with_alpha(this: Id, _: Sel, a: f64) -> Id {
    let [r, g, b, _] = rgba(this);
    color([r, g, b, a])
}
extern "C" fn color_part(this: Id, cmd: Sel) -> f64 {
    rgba(this)[match sel_name(cmd).as_ref() { "redComponent" => 0, "greenComponent" => 1, "blueComponent" => 2, _ => 3 }]
}
extern "C" fn color_space_name(_this: Id, _: Sel) -> Id {
    s("NSCalibratedRGBColorSpace")
}
/// Mixed with white, or with black.
extern "C" fn color_toward(this: Id, cmd: Sel, level: f64) -> Id {
    let end = if sel_name(cmd).starts_with("highlight") { 1.0 } else { 0.0 };
    let [r, g, b, a] = rgba(this);
    let mix = |c: f64| c + (end - c) * level;
    color([mix(r), mix(g), mix(b), a])
}
extern "C" fn color_space(_this: Id, _: Sel) -> Id {
    static SPACE: AtomicUsize = AtomicUsize::new(0);
    crate::objc::system::singleton(&SPACE, "NSColorSpace")
}
/// NSColorTypeComponentBased, NSColorSpaceModelRGB and 4 components.
extern "C" fn color_type(_this: Id, _: Sel) -> isize {
    0
}
extern "C" fn color_model(_this: Id, _: Sel) -> isize {
    1
}
extern "C" fn color_parts(_this: Id, _: Sel) -> isize {
    4
}

// ---- displays ----

/// NSWindowDepthTwentyfourBitRGB
pub extern "C" fn screen_depth(_this: Id, _: Sel) -> i32 {
    0x208
}
extern "C" fn bits_per_pixel(_depth: i32) -> isize {
    24
}
extern "C" fn bits_per_sample(_depth: i32) -> isize {
    8
}
extern "C" fn display_yes(_display: u32) -> i32 {
    1
}
extern "C" fn display_none(_display: u32) -> u32 {
    0
}
/// One display, so one fixed id.
extern "C" fn display_uuid(_display: u32) -> Id {
    static ID: AtomicUsize = AtomicUsize::new(0);
    crate::objc::system::singleton(&ID, "NSObject")
}
extern "C" fn display_mode(_display: u32) -> Id {
    new_of("NSObject")
}
extern "C" fn mode_refresh_rate(_mode: Id) -> f64 {
    refresh_rate()
}
/// kCGErrorSuccess, or a count or a number that stays 0.
extern "C" fn zero() -> usize {
    0
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

// ---- CGEvent: where the pointer is, and moving it (QCursor::setPos) ----

struct CgEvent(Point);
fn event_at(p: Point) -> Id {
    let obj = create_instance(class_named("NSObject").unwrap());
    set_state(obj, CgEvent(p));
    obj
}
extern "C" fn event_now(_source: Id) -> Id {
    let p = super::desk::mouse_location(0, 0);
    event_at(Point { x: p.x, y: super::display_bounds(false).size.h - p.y })
}
extern "C" fn event_mouse(_source: Id, _kind: u32, p: Point, _button: u32) -> Id {
    event_at(p)
}
extern "C" fn event_place(event: Id) -> Point {
    state::<CgEvent>(event).map_or(Point::default(), |e| e.0)
}
/// Only pointer moves are ever posted.
extern "C" fn event_post(_tap: u32, event: Id) {
    super::cg_warp(event_place(event));
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_NSBitsPerPixelFromDepth" => bits_per_pixel, "_NSBitsPerSampleFromDepth" => bits_per_sample,
        "_CGDisplayIsMain" => display_yes, "_CGDisplayMirrorsDisplay" => display_none, "_CGDisplayCreateUUIDFromDisplayID" => display_uuid,
        "_CGDisplayIsOnline" => display_yes, "_CGDisplayIsActive" => display_yes, "_CGDisplayIsAsleep" => zero, "_CGDisplayCopyDisplayMode" => display_mode,
        "_CGDisplayModeGetRefreshRate" => mode_refresh_rate, "_CGDisplayRegisterReconfigurationCallback" => zero,
        "_CGDisplayRemoveReconfigurationCallback" => zero, "_CGDisplayVendorNumber" => zero, "_CGDisplayModelNumber" => zero,
        "_CGDisplaySerialNumber" => zero, "_os_log_type_enabled" => zero, "_CGEventCreate" => event_now, "_CGEventCreateMouseEvent" => event_mouse, "_CGEventGetLocation" => event_place, "_CGEventPost" => event_post,
        "_CGEventGetIntegerValueField" => zero, "_CGEventTapCreateForPid" => zero, "_CGEventTapEnable" => zero,
    }
}

/// Scroll bars that stay and take their own room (0), not the ones that lie on top (1).
extern "C" fn scroller_style(_cls: Id, _: Sel) -> isize {
    0
}
/// macOS's widths: 15 points, 11 for the small control size (1).
extern "C" fn scroller_width(_cls: Id, _: Sel, size: usize, _style: isize) -> f64 {
    if size == 1 { 11.0 } else { 15.0 }
}

pub fn define() {
    let object = class_named("NSObject");
    define_class("NSScroller", class_named("NSControl").or(class_named("NSView")), 8, &[], m! { "preferredScrollerStyle" => scroller_style, "scrollerWidthForControlSize:scrollerStyle:" => scroller_width });
    define_class("NSMenu", object, 8, m! {
        "initWithTitle:" => menu_init, "title" => get, "setTitle:" => set_object, "itemArray" => menu_items, "addItem:" => menu_add,
        "insertItem:atIndex:" => menu_insert, "addItemWithTitle:action:keyEquivalent:" => menu_add_new, "removeItem:" => menu_remove,
        "removeItemAtIndex:" => menu_remove_at, "removeAllItems" => menu_clear, "numberOfItems" => menu_count, "itemAtIndex:" => menu_at,
        "indexOfItem:" => menu_index, "indexOfItemWithSubmenu:" => menu_index_of_submenu, "itemWithTag:" => menu_tagged,
        "itemWithTitle:" => menu_titled, "delegate" => get, "setDelegate:" => set, "supermenu" => get, "setSupermenu:" => set,
        "autoenablesItems" => get, "setAutoenablesItems:" => set, "setMinimumWidth:" => ignore, "setFont:" => ignore,
    }, &[]);
    define_class("NSMenuItem", object, 8, m! {
        "init" => item_plain_init,
        "initWithTitle:action:keyEquivalent:" => item_init, "title" => get, "setTitle:" => set_object, "action" => get, "setAction:" => set,
        "target" => get, "setTarget:" => set, "tag" => get, "setTag:" => set, "submenu" => get, "setSubmenu:" => item_set_submenu,
        "hasSubmenu" => item_has_submenu, "menu" => get, "isEnabled" => get, "setEnabled:" => set, "isHidden" => get, "setHidden:" => set,
        "state" => get, "setState:" => set, "image" => get, "setImage:" => set_object, "isSeparatorItem" => get,
        "keyEquivalent" => get, "setKeyEquivalent:" => set_object, "keyEquivalentModifierMask" => get, "setKeyEquivalentModifierMask:" => set,
        "view" => get, "setView:" => set_object, "attributedTitle" => get, "setAttributedTitle:" => set_object, "toolTip" => get, "setToolTip:" => set_object,
    }, m! { "separatorItem" => item_separator });
    let named: Vec<(&str, usize)> = ["clear", "black", "white", "magenta", "darkGray", "link", "selectedContentBackground", "alternateSelectedControl",
        "keyboardFocusIndicator", "selectedControl", "selectedTextBackground", "windowBackground", "control", "unemphasizedSelectedContentBackground", "unemphasizedSelectedText", "unemphasizedSelectedTextBackground",
        "controlBackground", "textBackground", "grid", "separator", "shadow", "secondaryLabel", "tertiaryLabel", "quaternaryLabel",
        "disabledControlText", "controlText", "text", "label", "headerText", "selectedControlText", "selectedText", "windowFrameText",
        "alternateSelectedControlText", "selectedMenuItemText"]
        .iter().map(|n| (&*format!("{n}Color").leak(), color_named as *const () as usize)).collect();
    let mut makers = named;
    makers.extend_from_slice(m! {
        "colorWithRed:green:blue:alpha:" => color_rgba, "colorWithSRGBRed:green:blue:alpha:" => color_rgba,
        "colorWithCalibratedRed:green:blue:alpha:" => color_rgba, "colorWithDeviceRed:green:blue:alpha:" => color_rgba,
        "colorWithWhite:alpha:" => color_white, "colorWithCalibratedWhite:alpha:" => color_white,
        "controlAlternatingRowBackgroundColors" => color_alternating, "alternatingContentBackgroundColors" => color_alternating,
    });
    define_class("NSColor", object, 8, m! {
        "colorUsingType:" => color_of_type, "colorUsingColorSpace:" => color_self, "colorUsingColorSpaceName:" => color_in_space_named,
        "getRed:green:blue:alpha:" => color_get_rgba, "getWhite:alpha:" => color_get_white, "colorWithAlphaComponent:" => color_with_alpha,
        "redComponent" => color_part, "greenComponent" => color_part, "blueComponent" => color_part, "alphaComponent" => color_part,
        "colorSpaceName" => color_space_name, "catalogNameComponent" => zero, "colorNameComponent" => zero, "highlightWithLevel:" => color_toward, "shadowWithLevel:" => color_toward,
        "type" => color_type, "colorSpace" => color_space, "numberOfComponents" => color_parts,
    }, &makers);
    define_class("NSColorSpace", object, 8, m! { "colorSpaceModel" => color_model, "numberOfColorComponents" => color_parts }, m! {
        "genericRGBColorSpace" => color_space, "sRGBColorSpace" => color_space, "deviceRGBColorSpace" => color_space,
    });
}
extern "C" fn ignore() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_and_colours() {
        crate::objc::symbols();
        crate::appkit::symbols();
        let bar = menu_init(new_of("NSMenu"), 0, nsstring("Bar"));
        let file = menu_add_new(bar, 0, nsstring("File"), 0, 0);
        menu_insert(bar, 0, item_separator(class_named("NSMenuItem").unwrap() as Id, 0), 0);
        let sub = new_of("NSMenu");
        msg1(file, sel("setSubmenu:"), sub);
        assert_eq!((menu_count(bar, 0), menu_index(bar, 0, file), menu_index_of_submenu(bar, 0, sub)), (2, 1, 1));
        assert_eq!((menu_titled(bar, 0, nsstring("File")), msg0(file, sel("menu")), msg0(sub, sel("supermenu"))), (file, bar, bar));
        menu_remove(bar, 0, file);
        assert_eq!((menu_count(bar, 0), menu_index(bar, 0, file)), (1, -1));
        let half = color_with_alpha(color_rgba(0, 0, 0.1, 0.2, 0.3, 1.0), 0, 0.5);
        let mut out = [0.0; 4];
        let p = out.as_mut_ptr();
        unsafe { color_get_rgba(half, 0, p, p.add(1), p.add(2), p.add(3)) };
        assert_eq!(out, [0.1, 0.2, 0.3, 0.5]);
    }
}

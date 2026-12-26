//! A Metal view between ordinary widgets (Studio's 3D view): it gets a surface of its own, so its frames go straight from
//! Vulkan to the compositor and never pass through the window's picture. On Wayland that is a subsurface below the window,
//! seen through a hole that `desk::paint` leaves where the view is, so whatever lies over the view stays over it. On X11 it
//! is a child window, which lies above the window's own picture.

use super::gpu::{Gpu, instance_function};
use crate::appkit::desk::{place, visible};
use crate::appkit::Rect;
use crate::appkit::sdl::{self, Window as SdlWindow};
use crate::objc::Id;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

type Ptr = *mut c_void;

/// Where the view is, in the window system's units, from the window's top left corner.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spot {
    x: i32,
    y: i32,
    wide: i32,
    high: i32,
}
enum Native {
    /// `sub` ties the surface to the window's (`above`).
    Wayland { surface: Ptr, above: Ptr, sub: Ptr, viewport: Ptr },
    X11 { display: Ptr, window: u64 },
}
pub struct Child {
    native: Native,
    /// The window it belongs to (SDL's number for it; 0: it is gone). A view that moves to another one needs a new surface.
    pub parent: u32,
    /// The whole view, and the part of it that the views around it leave visible.
    spot: Spot,
    part: Spot,
    /// Wayland: the visible part and the picture's size that the surface was last told.
    told: Option<(Spot, Spot, u32, u32)>,
    /// On the screen, and still in the window when that was last painted. A hidden view's last picture would cover others.
    mapped: bool,
    seen: bool,
    /// X11: the views in front of it, which it must leave free, as last told.
    covered: Vec<[i32; 4]>,
}
unsafe impl Send for Child {}

fn spot(view: Id) -> Option<(*mut SdlWindow, Spot, Spot)> {
    let (window, ..) = crate::appkit::sdl_window_for_view(view);
    if window.is_null() {
        return None;
    }
    let k = crate::appkit::point_scale();
    let high = crate::appkit::window_height(view);
    let spot = |r: Rect| {
        let (x, y) = (r.origin.x * k, (high - r.origin.y - r.size.h) * k);
        let round = |v: f64| v.round() as i32;
        Spot { x: round(x), y: round(y), wide: round(x + r.size.w * k) - round(x), high: round(y + r.size.h * k) - round(y) }
    };
    Some((window, spot(place(view)), spot(visible(view))))
}
/// Which part of a picture (`wide` x `high`, filling `all`) to show, in 256ths of a pixel: x, y, width, height. Never beyond
/// the picture, because the compositor ends the program for that. `None`: all of it.
fn cut(all: Spot, part: Spot, wide: u32, high: u32) -> Option<[i32; 4]> {
    if all == part || all.wide <= 0 || all.high <= 0 {
        return None;
    }
    let along = |from: i32, length: i32, whole: i32, size: u32| {
        let size = size as i64 * 256;
        let at = |v: i32| (v as i64 * size / whole as i64).clamp(0, size);
        let start = at(from).min(size - 256);
        (start as i32, (at(from + length) - start).max(256) as i32)
    };
    let (x, w) = along(part.x - all.x, part.wide, all.wide, wide);
    let (y, h) = along(part.y - all.y, part.high, all.high, high);
    Some([x, y, w, h])
}
pub fn number(window: *mut SdlWindow) -> u32 {
    unsafe { sdl::SDL_GetWindowID(window) }
}
fn property(window: *mut SdlWindow, name: &CStr) -> Ptr {
    unsafe { sdl::SDL_GetPointerProperty(sdl::SDL_GetWindowProperties(window), name.as_ptr(), std::ptr::null_mut()) }
}

impl Child {
    /// The surface for a view that is in a window, and Vulkan's handle on it.
    pub fn new(g: &Gpu, view: Id) -> Option<(Child, u64)> {
        let (parent, spot, part) = spot(view)?;
        let native = if wayland() { on_wayland(parent, part)? } else { on_x11(parent, spot, part)? };
        #[repr(C)]
        struct CreateInfo {
            kind: u32,
            next: *const c_void,
            flags: u32,
            display: Ptr,
            window: u64,
        }
        let (name, kind, display, window) = match native {
            Native::Wayland { surface, .. } => (c"vkCreateWaylandSurfaceKHR", 1000006000, property(parent, c"SDL.window.wayland.display"), surface as u64),
            Native::X11 { display, window } => (c"vkCreateXlibSurfaceKHR", 1000004000, display, window),
        };
        let info = CreateInfo { kind, next: std::ptr::null(), flags: 0, display, window };
        let mut out = 0;
        let r = unsafe {
            let make = instance_function(g.instance, name);
            if make == 0 {
                eprintln!("starlight-rt: 3D view: the driver lacks {}", name.to_string_lossy());
                return None;
            }
            let make: extern "C" fn(usize, *const CreateInfo, *const c_void, *mut u64) -> i32 = std::mem::transmute(make);
            make(g.instance, &info, std::ptr::null(), &mut out)
        };
        if r != 0 {
            eprintln!("starlight-rt: 3D view: {} failed ({r})", name.to_string_lossy());
            return None;
        }
        Some((Child { native, parent: number(parent), spot, part, told: None, mapped: true, seen: false, covered: Vec::new() }, out))
    }
    /// Follows the view (main thread, as the window is painted: the new place counts from the window's next picture on).
    pub fn follow(&mut self, view: Id) {
        let Some((window, new, part)) = spot(view) else { return };
        if number(window) != self.parent || part.wide <= 0 || part.high <= 0 {
            return;
        }
        self.seen = true;
        self.map(true);
        if (new, part) == (self.spot, self.part) {
            return;
        }
        (self.spot, self.part) = (new, part);
        match self.native {
            Native::Wayland { sub, .. } => {
                wl().request(sub, 1, &[part.x as u64, part.y as u64]);
                self.redress();
            }
            Native::X11 { display, window } => {
                let x = x11();
                (x.place)(display, window, new.x, new.y, new.wide as u32, new.high as u32);
                shape(x, display, window, new, part, &self.covered);
                (x.flush)(display);
            }
        }
    }
    /// X11, where the view's window lies above the picture of all others: cuts it out where opaque ones are in front
    /// (x, y, width, height in the window). Studio's Toolbox lies under its web page.
    pub fn uncover(&mut self, covered: Vec<[i32; 4]>) {
        if let Native::X11 { display, window } = self.native
            && covered != self.covered
        {
            self.covered = covered;
            shape(x11(), display, window, self.spot, self.part, &self.covered);
            (x11().flush)(display);
        }
    }
    /// The view changed, maybe without drawing again: its last picture must fit all the same.
    fn redress(&mut self) {
        if let (Some((.., wide, high)), Native::Wayland { surface, .. }) = (self.told, &self.native) {
            let surface = *surface;
            self.dress(wide, high);
            wl().request(surface, 6, &[]);
            wl().flush();
        }
    }
    /// A picture of this size is about to be shown. The caller lets nobody else at this until it is.
    pub fn dress(&mut self, wide: u32, high: u32) {
        let now = Some((self.spot, self.part, wide, high));
        let Native::Wayland { viewport, .. } = self.native else { return };
        if viewport.is_null() || self.told == now {
            return;
        }
        self.told = now;
        let w = wl();
        w.request(viewport, 1, &cut(self.spot, self.part, wide, high).unwrap_or([-256; 4]).map(|v| v as u32 as u64));
        w.request(viewport, 2, &[self.part.wide.max(1) as u64, self.part.high.max(1) as u64]);
    }
    /// Its window has been painted: without the view, if `follow` was not called (another tab is in front).
    pub fn painted(&mut self) {
        let seen = std::mem::take(&mut self.seen);
        self.map(seen);
    }
    fn map(&mut self, yes: bool) {
        if self.mapped == yes {
            return;
        }
        self.mapped = yes;
        match self.native {
            // A surface without its tie to the window would lose its picture, and Studio does not draw a view again when it
            // comes back. So it shrinks to a pixel under the window's corner; `follow` brings it back.
            Native::Wayland { sub, viewport, .. } if !yes && !viewport.is_null() => {
                self.part = Spot { wide: 1, high: 1, ..self.spot };
                wl().request(sub, 1, &[0, 0]);
                self.redress();
            }
            Native::Wayland { .. } => {}
            Native::X11 { display, window } => {
                (if yes { x11().show } else { x11().hide })(display, window);
                (x11().flush)(display);
            }
        }
    }
    /// Above every other 3D view of the window. (X11's lie in the order of their making.)
    pub fn raise(&self) {
        if let Native::Wayland { above, sub, .. } = self.native {
            wl().request(sub, 3, &[above as u64]); // right below the window
        }
    }
    /// X11's pictures are as large as the window, so it gets the size that the program is about to draw. `follow` catches up.
    pub fn fit(&self, wide: u32, high: u32) {
        if let Native::X11 { display, window } = self.native {
            (x11().resize)(display, window, wide, high);
            (x11().sync)(display, 0);
        }
    }
    /// The window is about to go. X11 would take this one along, under Vulkan's feet.
    pub fn orphan(&mut self) {
        self.parent = 0;
        if let Native::X11 { display, window } = self.native {
            let x = x11();
            (x.hide)(display, window);
            (x.move_to)(display, window, (x.root)(display), 0, 0);
            (x.flush)(display);
        }
    }
    /// After the Vulkan surface is gone.
    pub fn destroy(self) {
        match self.native {
            Native::Wayland { surface, sub, viewport, .. } => {
                let w = wl();
                if !viewport.is_null() {
                    w.destroy(viewport);
                }
                w.destroy(sub);
                w.destroy(surface);
                w.flush();
            }
            Native::X11 { display, window } => {
                (x11().destroy)(display, window);
                (x11().flush)(display);
            }
        }
    }
}
pub fn wayland() -> bool {
    let name = unsafe { sdl::SDL_GetCurrentVideoDriver() };
    !name.is_null() && unsafe { CStr::from_ptr(name) } == c"wayland"
}

unsafe fn library(name: &CStr) -> Ptr {
    unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }
}
/// A function of a library that the desktop runs on: SDL uses it too.
macro_rules! get {
    ($lib:expr, $name:literal) => {{
        let p = libc::dlsym($lib, $name.as_ptr());
        assert!(!p.is_null(), "{} is missing", $name.to_string_lossy());
        #[allow(clippy::missing_transmute_annotations)] // to the fn pointer type it goes into
        std::mem::transmute(p)
    }};
}

// ---- Wayland: libwayland-client, called by hand ----------------------------------------------------------

#[repr(C)]
struct Message {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const Interface,
}
#[repr(C)]
struct Interface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const Message,
    event_count: c_int,
    events: *const Message,
}
const DESTROY: u32 = 1;
struct Wl {
    display: Ptr,
    queue: Ptr,
    compositor: Ptr,
    subcompositor: Ptr,
    viewporter: Ptr,
    surface: *const Interface,
    subsurface: *const Interface,
    region: *const Interface,
    viewport: *const Interface,
    marshal: extern "C" fn(Ptr, u32, *const Interface, u32, u32, *mut u64) -> Ptr,
    version: extern "C" fn(Ptr) -> u32,
    flush: extern "C" fn(Ptr) -> c_int,
    pending: extern "C" fn(Ptr, Ptr) -> c_int,
}
unsafe impl Send for Wl {}
unsafe impl Sync for Wl {}
impl Wl {
    fn request(&self, object: Ptr, number: u32, args: &[u64]) {
        (self.marshal)(object, number, std::ptr::null(), (self.version)(object), 0, args.to_vec().as_mut_ptr());
    }
    /// A request that makes an object (its first argument here; more may follow).
    fn make(&self, object: Ptr, number: u32, what: *const Interface, args: &[u64]) -> Ptr {
        (self.marshal)(object, number, what, (self.version)(object), 0, args.to_vec().as_mut_ptr()) // it writes the new object's number there
    }
    /// Every object used here is destroyed by its request 0.
    fn destroy(&self, object: Ptr) {
        (self.marshal)(object, 0, std::ptr::null(), (self.version)(object), DESTROY, std::ptr::null_mut());
    }
    fn flush(&self) {
        (self.pending)(self.display, self.queue); // what the surfaces hear (which screen they are on) is of no use
        (self.flush)(self.display);
    }
}
static WL: OnceLock<Wl> = OnceLock::new();
fn wl() -> &'static Wl {
    WL.get().unwrap()
}

/// The compositor's globals: their numbers and versions, by name.
extern "C" fn global(found: *mut Vec<(String, u32, u32)>, _registry: Ptr, name: u32, interface: *const c_char, version: u32) {
    unsafe { (*found).push((CStr::from_ptr(interface).to_string_lossy().into_owned(), name, version)) };
}
extern "C" fn global_gone(_found: Ptr, _registry: Ptr, _name: u32) {}

/// wp_viewporter, which libwayland-client does not bring along.
fn viewporter_interfaces(surface: *const Interface) -> (*const Interface, *const Interface) {
    let none: &'static [*const Interface] = Box::leak(vec![std::ptr::null(); 4].into_boxed_slice());
    let message = |name: &'static CStr, signature: &'static CStr, types: &'static [*const Interface]| Message { name: name.as_ptr(), signature: signature.as_ptr(), types: types.as_ptr() };
    let methods = Box::leak(vec![message(c"destroy", c"", none), message(c"set_source", c"ffff", none), message(c"set_destination", c"ii", none)].into_boxed_slice());
    let viewport: &'static Interface = Box::leak(Box::new(Interface { name: c"wp_viewport".as_ptr(), version: 1, method_count: 3, methods: methods.as_ptr(), event_count: 0, events: std::ptr::null() }));
    let types: &'static [*const Interface] = Box::leak(vec![viewport as *const Interface, surface].into_boxed_slice());
    let methods = Box::leak(vec![message(c"destroy", c"", none), message(c"get_viewport", c"no", types)].into_boxed_slice());
    let viewporter = Box::leak(Box::new(Interface { name: c"wp_viewporter".as_ptr(), version: 1, method_count: 2, methods: methods.as_ptr(), event_count: 0, events: std::ptr::null() }));
    (viewporter, viewport)
}
fn connect(display: Ptr) -> Wl {
    unsafe {
        let lib = library(c"libwayland-client.so.0");
        assert!(!lib.is_null(), "libwayland-client is missing");
        let make_queue: extern "C" fn(Ptr) -> Ptr = get!(lib, c"wl_display_create_queue");
        let wrap: extern "C" fn(Ptr) -> Ptr = get!(lib, c"wl_proxy_create_wrapper");
        let unwrap: extern "C" fn(Ptr) = get!(lib, c"wl_proxy_wrapper_destroy");
        let set_queue: extern "C" fn(Ptr, Ptr) = get!(lib, c"wl_proxy_set_queue");
        let listen: extern "C" fn(Ptr, *const [usize; 2], *mut Vec<(String, u32, u32)>) -> c_int = get!(lib, c"wl_proxy_add_listener");
        let roundtrip: extern "C" fn(Ptr, Ptr) -> c_int = get!(lib, c"wl_display_roundtrip_queue");
        let forget: extern "C" fn(Ptr) = get!(lib, c"wl_proxy_destroy");
        let interface = |name: &CStr| libc::dlsym(lib, name.as_ptr()) as *const Interface;
        let (surface, registry_interface) = (interface(c"wl_surface_interface"), interface(c"wl_registry_interface"));
        let (viewporter_interface, viewport) = viewporter_interfaces(surface);
        let mut w = Wl {
            display, queue: make_queue(display), compositor: std::ptr::null_mut(), subcompositor: std::ptr::null_mut(), viewporter: std::ptr::null_mut(),
            surface, subsurface: interface(c"wl_subsurface_interface"), region: interface(c"wl_region_interface"), viewport,
            marshal: get!(lib, c"wl_proxy_marshal_array_flags"), version: get!(lib, c"wl_proxy_get_version"), flush: get!(lib, c"wl_display_flush"),
            pending: get!(lib, c"wl_display_dispatch_queue_pending"),
        };
        // A queue of its own: SDL reads the display's usual one, on its own terms.
        let own = wrap(display);
        set_queue(own, w.queue);
        let registry = w.make(own, 1, registry_interface, &[0]);
        unwrap(own);
        let mut found = Vec::new();
        static LISTENER: OnceLock<[usize; 2]> = OnceLock::new();
        listen(registry, LISTENER.get_or_init(|| [global as *const () as usize, global_gone as *const () as usize]), &mut found);
        roundtrip(display, w.queue);
        let bind = |what: *const Interface, most: u32| {
            let name = CStr::from_ptr((*what).name);
            let Some((_, number, version)) = found.iter().find(|f| f.0.as_bytes() == name.to_bytes()) else { return std::ptr::null_mut() };
            let version = (*version).min(most);
            (w.marshal)(registry, 0, what, version, 0, [*number as u64, name.as_ptr() as u64, version as u64, 0].as_mut_ptr())
        };
        let (compositor, subcompositor) = (bind(interface(c"wl_compositor_interface"), 4), bind(interface(c"wl_subcompositor_interface"), 1));
        let viewporter = bind(viewporter_interface, 1);
        (w.compositor, w.subcompositor, w.viewporter) = (compositor, subcompositor, viewporter);
        forget(registry);
        w
    }
}
fn on_wayland(parent: *mut SdlWindow, at: Spot) -> Option<Native> {
    let above = property(parent, c"SDL.window.wayland.surface");
    let display = property(parent, c"SDL.window.wayland.display");
    if above.is_null() || display.is_null() {
        return None;
    }
    let w = WL.get_or_init(|| connect(display));
    if w.compositor.is_null() || w.subcompositor.is_null() {
        eprintln!("starlight-rt: 3D view: the compositor has no subsurfaces");
        return None;
    }
    let surface = w.make(w.compositor, 0, w.surface, &[0]);
    let sub = w.make(w.subcompositor, 1, w.subsurface, &[0, surface as u64, above as u64]);
    w.request(sub, 1, &[at.x as u64, at.y as u64]);
    w.request(sub, 3, &[above as u64]); // below the window
    w.request(sub, 5, &[]); // its frames do not wait for the window's
    // Every click is the window's: Qt decides what is under the pointer.
    let empty = w.make(w.compositor, 1, w.region, &[0]);
    w.request(surface, 5, &[empty as u64]);
    w.destroy(empty);
    let mut viewport = std::ptr::null_mut();
    if !w.viewporter.is_null() {
        viewport = w.make(w.viewporter, 1, w.viewport, &[0, surface as u64]);
    }
    w.flush();
    Some(Native::Wayland { surface, above, sub, viewport })
}
/// The parts of a window that take the mouse (`None`: all), in its own units, from its next picture on. SDL's
/// `SDL_SetWindowShape` does this on X11 only.
pub fn takes_mouse(window: *mut SdlWindow, parts: Option<&[sdl::Rect]>) {
    let (surface, display) = (property(window, c"SDL.window.wayland.surface"), property(window, c"SDL.window.wayland.display"));
    if surface.is_null() || display.is_null() {
        return;
    }
    let w = WL.get_or_init(|| connect(display));
    let region = parts.map(|parts| {
        let region = w.make(w.compositor, 1, w.region, &[0]);
        parts.iter().for_each(|r| w.request(region, 1, &[r.x as u64, r.y as u64, r.w as u64, r.h as u64]));
        region
    });
    w.request(surface, 5, &[region.map_or(0, |r| r as u64)]);
    region.into_iter().for_each(|r| w.destroy(r));
}

// ---- X11 -------------------------------------------------------------------------------------------------

struct X11 {
    place: extern "C" fn(Ptr, u64, c_int, c_int, u32, u32) -> c_int,
    flush: extern "C" fn(Ptr) -> c_int,
    destroy: extern "C" fn(Ptr, u64) -> c_int,
    show: extern "C" fn(Ptr, u64) -> c_int,
    hide: extern "C" fn(Ptr, u64) -> c_int,
    move_to: extern "C" fn(Ptr, u64, u64, c_int, c_int) -> c_int,
    root: extern "C" fn(Ptr) -> u64,
    resize: extern "C" fn(Ptr, u64, u32, u32) -> c_int,
    sync: extern "C" fn(Ptr, c_int) -> c_int,
    /// XShapeCombineRectangles (libXext).
    shape: Option<Shape>,
}
type Shape = extern "C" fn(Ptr, u64, c_int, c_int, c_int, *const [i16; 4], c_int, c_int, c_int);
/// Cuts the window off at the edges of what holds the view.
fn shape(x: &X11, display: Ptr, window: u64, all: Spot, part: Spot, covered: &[[i32; 4]]) {
    const SET: c_int = 0;
    const SUBTRACT: c_int = 3;
    if let Some(shape) = x.shape {
        let own = |r: [i32; 4]| [r[0] - all.x, r[1] - all.y, r[2], r[3]].map(|v| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
        shape(display, window, 0, 0, 0, &own([part.x, part.y, part.wide, part.high]), 1, SET, 0);
        let covered: Vec<_> = covered.iter().map(|&r| own(r)).collect();
        shape(display, window, 0, 0, 0, covered.as_ptr(), covered.len() as c_int, SUBTRACT, 0);
    }
}
fn x11() -> &'static X11 {
    static X: OnceLock<X11> = OnceLock::new();
    X.get_or_init(|| unsafe {
        let (lib, ext) = (library(c"libX11.so.6"), library(c"libXext.so.6"));
        X11 { shape: if ext.is_null() { None } else { Some(get!(ext, c"XShapeCombineRectangles")) },
              place: get!(lib, c"XMoveResizeWindow"), flush: get!(lib, c"XFlush"), destroy: get!(lib, c"XDestroyWindow"), show: get!(lib, c"XMapWindow"), hide: get!(lib, c"XUnmapWindow"), move_to: get!(lib, c"XReparentWindow"),
              root: get!(lib, c"XDefaultRootWindow"), resize: get!(lib, c"XResizeWindow"), sync: get!(lib, c"XSync") }
    })
}
fn on_x11(parent: *mut SdlWindow, at: Spot, part: Spot) -> Option<Native> {
    let display = property(parent, c"SDL.window.x11.display");
    let above = unsafe { sdl::SDL_GetNumberProperty(sdl::SDL_GetWindowProperties(parent), c"SDL.window.x11.window".as_ptr(), 0) } as u64;
    if display.is_null() || above == 0 {
        return None;
    }
    unsafe {
        let lib = library(c"libX11.so.6");
        type Create = extern "C" fn(Ptr, u64, c_int, c_int, u32, u32, u32, c_int, u32, Ptr, u64, Ptr) -> u64;
        let create: Create = get!(lib, c"XCreateWindow");
        let window = create(display, above, at.x, at.y, at.wide.max(1) as u32, at.high.max(1) as u32, 0, 0, 1, std::ptr::null_mut(), 0, std::ptr::null_mut());
        if let Some(shape) = x11().shape {
            shape(display, window, 2, 0, 0, std::ptr::null(), 0, 0, 0); // no input: every click is the window's
        }
        shape(x11(), display, window, at, part, &[]);
        (x11().show)(display, window);
        (x11().flush)(display);
        Some(Native::X11 { display, window })
    }
}

#[test]
fn a_view_is_cut_off_at_the_edges_of_what_holds_it() {
    let all = Spot { x: 112, y: 834, wide: 1168, high: 100 };
    assert_eq!(cut(all, all, 1168, 100), None);
    assert_eq!(cut(all, Spot { high: 27, ..all }, 1168, 100), Some([0, 0, 1168 * 256, 27 * 256]));
    // A picture of another size than the view (it is being resized) is cut in proportion, never beyond its edges.
    assert_eq!(cut(all, Spot { y: 884, high: 50, ..all }, 584, 10), Some([0, 5 * 256, 584 * 256, 5 * 256]));
    assert_eq!(cut(all, Spot { y: 933, high: 1, ..all }, 1168, 1), Some([0, 0, 1168 * 256, 256]));
}

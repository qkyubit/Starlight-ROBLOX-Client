//! NSBitmapImageRep, NSImage and custom NSCursor: enough for a game to build a cursor from its
//! own pixels (Roblox fills `bitmapData` itself) and show it as an SDL color cursor.

use super::sdl;
use super::{Point, Size};
use crate::objc::*;

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

struct Bitmap {
    pixels: Vec<u8>,
    wide: usize,
    high: usize,
    row: usize,
    format: usize,
}

struct Image {
    size: Size,
    reps: Vec<Id>,
}
impl Drop for Image {
    fn drop(&mut self) {
        self.reps.iter().for_each(|&r| release(r));
    }
}

struct Cursor(*mut sdl::Cursor);
impl Drop for Cursor {
    fn drop(&mut self) {
        unsafe { sdl::SDL_DestroyCursor(self.0) };
    }
}

/// Only meshed RGBA (8 bits a sample) is supported; planar data or other depths give nil.
#[allow(clippy::too_many_arguments)]
extern "C" fn rep_init_planes(
    this: Id, _: Sel, planes: *const *mut u8, wide: isize, high: isize, bps: isize, spp: isize, _alpha: bool,
    planar: bool, _space: Id, format: usize, row: isize, bpp: isize,
) -> Id {
    let bpp = if bpp == 0 { bps * spp } else { bpp };
    if bps != 8 || planar || wide <= 0 || high <= 0 || bpp % 8 != 0 {
        release(this);
        return 0;
    }
    let (wide, high) = (wide as usize, high as usize);
    let row = if row == 0 { wide * bpp as usize / 8 } else { row as usize };
    let mut pixels = vec![0u8; row * high];
    if !planes.is_null() && unsafe { !(*planes).is_null() } {
        // ponytail: copies caller-owned planes instead of aliasing them; alias if a caller writes after init.
        unsafe { std::ptr::copy_nonoverlapping(*planes, pixels.as_mut_ptr(), pixels.len()) };
    }
    set_state(this, Bitmap { pixels, wide, high, row, format });
    this
}
fn bitmap(this: Id) -> Option<&'static mut Bitmap> {
    state::<Bitmap>(this)
}
extern "C" fn rep_data(this: Id, _: Sel) -> *mut u8 {
    bitmap(this).map_or(std::ptr::null_mut(), |b| b.pixels.as_mut_ptr())
}
extern "C" fn rep_wide(this: Id, _: Sel) -> isize {
    bitmap(this).map_or(0, |b| b.wide as isize)
}
extern "C" fn rep_high(this: Id, _: Sel) -> isize {
    bitmap(this).map_or(0, |b| b.high as isize)
}
extern "C" fn rep_row(this: Id, _: Sel) -> isize {
    bitmap(this).map_or(0, |b| b.row as isize)
}

extern "C" fn rep_size(this: Id, _: Sel) -> Size {
    bitmap(this).map_or(Size::default(), |b| Size { w: b.wide as f64, h: b.high as f64 })
}

extern "C" fn image_init_size(this: Id, _: Sel, size: Size) -> Id {
    set_state(this, Image { size, reps: Vec::new() });
    this
}
fn image(this: Id) -> &'static mut Image {
    if state::<Image>(this).is_none() {
        set_state(this, Image { size: Size::default(), reps: Vec::new() });
    }
    state::<Image>(this).unwrap()
}
extern "C" fn image_add_rep(this: Id, _: Sel, rep: Id) {
    image(this).reps.push(retain(rep));
}
extern "C" fn image_set_size(this: Id, _: Sel, size: Size) {
    image(this).size = size;
}
extern "C" fn image_size(this: Id, _: Sel) -> Size {
    image(this).size
}
extern "C" fn image_reps(this: Id, _: Sel) -> Id {
    autorelease(crate::objc::collections::array(image(this).reps.clone()))
}
extern "C" fn image_named(_cls: Id, _: Sel, _name: Id) -> Id {
    0
}

/// Straight RGBA for SDL: un-premultiplies (AppKit's default) and moves a leading alpha last.
fn rgba(b: &Bitmap) -> Vec<u8> {
    const ALPHA_FIRST: usize = 1;
    const NON_PREMULTIPLIED: usize = 2;
    let spp = b.row / b.wide;
    let mut out = Vec::with_capacity(b.wide * b.high * 4);
    for y in 0..b.high {
        for px in b.pixels[y * b.row..y * b.row + b.wide * spp].chunks_exact(spp) {
            let mut p = match (spp, b.format & ALPHA_FIRST != 0) {
                (4, false) => [px[0], px[1], px[2], px[3]],
                (4, true) => [px[1], px[2], px[3], px[0]],
                (3, _) => [px[0], px[1], px[2], 255],
                _ => [px[0], px[0], px[0], px.get(1).copied().unwrap_or(255)],
            };
            let a = p[3] as u32;
            if b.format & NON_PREMULTIPLIED == 0 && a != 0 && a != 255 {
                for c in &mut p[..3] {
                    *c = (*c as u32 * 255 / a).min(255) as u8;
                }
            }
            out.extend_from_slice(&p);
        }
    }
    out
}

extern "C" fn cursor_init_image(this: Id, _: Sel, img: Id, hot: Point) -> Id {
    // STARLIGHT_SYSTEM_CURSOR: no image cursors, so `set` shows the desktop's own pointer.
    static SYSTEM: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("STARLIGHT_SYSTEM_CURSOR").is_some());
    if *SYSTEM {
        return this;
    }
    let Some(b) = image(img).reps.iter().find_map(|&r| bitmap(r)) else { return this };
    let size = image(img).size;
    let scale = if size.w > 0.0 { b.wide as f64 / size.w } else { 1.0 };
    let mut px = rgba(b);
    unsafe {
        let surface = sdl::SDL_CreateSurfaceFrom(b.wide as i32, b.high as i32, sdl::PIXELFORMAT_ABGR8888, px.as_mut_ptr().cast(), b.wide as i32 * 4);
        if surface.is_null() {
            return this;
        }
        let cursor = sdl::SDL_CreateColorCursor(surface, (hot.x * scale) as i32, (hot.y * scale) as i32);
        sdl::SDL_DestroySurface(surface);
        if !cursor.is_null() {
            set_state(this, Cursor(cursor));
        }
    }
    this
}
/// A custom cursor shows its pixels; the shared system cursors all restore the default arrow.
pub extern "C" fn cursor_set(this: Id, _: Sel) {
    show_cursor(state::<Cursor>(this).map_or_else(|| unsafe { sdl::SDL_GetDefaultCursor() }, |c| c.0));
}
fn show_cursor(cursor: *mut sdl::Cursor) {
    if !super::webpanel::hold_cursor(Some(cursor), None) {
        unsafe { sdl::SDL_SetCursor(cursor) };
    }
}

pub fn install() {
    let object = class_named("NSObject");
    let rep = define_class("NSImageRep", object, 8, &[], &[]);
    define_class(
        "NSBitmapImageRep",
        Some(rep),
        8,
        m! {
            "initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bitmapFormat:bytesPerRow:bitsPerPixel:" => rep_init_planes,
            "bitmapData" => rep_data, "pixelsWide" => rep_wide, "pixelsHigh" => rep_high, "bytesPerRow" => rep_row, "size" => rep_size,
        },
        &[],
    );
    define_class(
        "NSImage",
        object,
        8,
        m! { "initWithSize:" => image_init_size, "addRepresentation:" => image_add_rep, "setSize:" => image_set_size,
             "size" => image_size, "representations" => image_reps },
        m! { "imageNamed:" => image_named },
    );
    use super::{cursor_hide, cursor_shared, cursor_unhide};
    define_class(
        "NSCursor",
        object,
        8,
        m! { "initWithImage:hotSpot:" => cursor_init_image, "set" => cursor_set, "push" => cursor_set, "pop" => cursor_pop,
             "setOnMouseEntered:" => cursor_ignore1, "setOnMouseExited:" => cursor_ignore1 },
        m! { "arrowCursor" => cursor_shared, "IBeamCursor" => cursor_shared, "pointingHandCursor" => cursor_shared,
             "currentCursor" => cursor_shared, "hide" => cursor_hide, "unhide" => cursor_unhide },
    );
}

extern "C" fn cursor_ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn cursor_pop(_this: Id, _: Sel) {
    show_cursor(unsafe { sdl::SDL_GetDefaultCursor() });
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_unpremultiplies_and_reorders() {
        let b = Bitmap { pixels: vec![64, 0, 0, 128, 9, 1, 2, 3], wide: 2, high: 1, row: 8, format: 0 };
        assert_eq!(rgba(&b), vec![127, 0, 0, 128, 255, 85, 170, 3]);
        let first = Bitmap { pixels: vec![255, 1, 2, 3], wide: 1, high: 1, row: 4, format: 1 | 2 };
        assert_eq!(rgba(&first), vec![1, 2, 3, 255]);
    }
}

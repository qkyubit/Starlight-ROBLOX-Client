//! NSBitmapImageRep, NSImage and custom NSCursor: enough for a game to build a cursor from its
//! own pixels (Roblox fills `bitmapData` itself) and show it as an SDL color cursor.

use super::sdl;
use super::{Point, Size, new_of};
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

/// The pointer, and whether its picture is empty (Qt's way to hide it).
struct Cursor(*mut sdl::Cursor, bool);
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
pub fn size_of(picture: Id) -> Size {
    image(picture).size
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
    let Some(b) = image(img).reps.iter().find_map(|&r| bitmap(r)) else { return this };
    let size = image(img).size;
    let scale = if size.w > 0.0 { b.wide as f64 / size.w } else { 1.0 };
    let mut px = rgba(b);
    // The launcher's stand-in for Roblox's arrows (launcher/src/desktop-pointer.png): no picture, so `set` shows the desktop's own pointer.
    if px.starts_with(&[83, 76, 1, 1]) {
        return this;
    }
    unsafe {
        let surface = sdl::SDL_CreateSurfaceFrom(b.wide as i32, b.high as i32, sdl::PIXELFORMAT_ABGR8888, px.as_mut_ptr().cast(), b.wide as i32 * 4);
        if surface.is_null() {
            return this;
        }
        let cursor = sdl::SDL_CreateColorCursor(surface, (hot.x * scale) as i32, (hot.y * scale) as i32);
        sdl::SDL_DestroySurface(surface);
        if !cursor.is_null() {
            set_state(this, Cursor(cursor, px.iter().skip(3).step_by(4).all(|&a| a == 0)));
        }
    }
    this
}
/// One of the desktop's own pointers (SDL_SystemCursor), made once and kept.
pub fn system_cursor(shape: u32) -> Id {
    let obj = create_instance(class_named("NSCursor").unwrap());
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, std::sync::atomic::Ordering::Relaxed) };
    set_state(obj, Cursor(unsafe { sdl::SDL_CreateSystemCursor(shape) }, false));
    obj
}
/// A custom cursor shows its pixels; the shared system cursors all restore the default arrow.
pub extern "C" fn cursor_set(this: Id, _: Sel) {
    if super::desk::debug() {
        eprintln!("starlight-rt: pointer {this:x}: {}", match state::<Cursor>(this) { Some(c) if c.1 => "empty", Some(_) => "a picture", None => "the desktop's" });
    }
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
            "bitmapData" => rep_data, "pixelsWide" => rep_wide, "pixelsHigh" => rep_high, "bytesPerRow" => rep_row, "size" => rep_size, "initWithCGImage:" => rep_init_cg, "setSize:" => rep_set_size,
        },
        &[],
    );
    define_class(
        "NSImage",
        object,
        8,
        m! { "initWithSize:" => image_init_size, "addRepresentation:" => image_add_rep, "setSize:" => image_set_size,
             "size" => image_size, "representations" => image_reps, "initWithCGImage:size:" => image_init_cg,
             "CGImageForProposedRect:context:hints:" => image_cg },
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

// ---- CGImage (Qt's pictures for pointers, drags and icons): an image is the NSBitmapImageRep that shows it ----

struct Provider(Vec<u8>);

extern "C" fn colour_space() -> Id {
    new_of("NSObject")
}
extern "C" fn drop_object(object: Id) {
    release(object);
}
/// Copies, so the caller's data can go at once.
extern "C" fn provider_with_data(info: usize, bytes: *const u8, size: usize, done: Option<extern "C" fn(usize, *const u8, usize)>) -> Id {
    let obj = new_of("NSObject");
    set_state(obj, Provider(if bytes.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(bytes, size) }.to_vec() }));
    if let Some(done) = done {
        done(info, bytes, size);
    }
    obj
}
extern "C" fn provider_with_cf_data(data: Id) -> Id {
    let obj = new_of("NSObject");
    set_state(obj, Provider(crate::objc::collections::bytes_of(data).to_vec()));
    obj
}
/// 32-bit pixels in any order, or 8-bit grey. `info` holds CGImageAlphaInfo (its low five bits) and the byte order.
#[allow(clippy::too_many_arguments)]
extern "C" fn cg_image(
    wide: usize, high: usize, _bits: usize, bpp: usize, row: usize, _space: Id, info: u32, provider: Id, _decode: usize, _smooth: bool, _intent: u32,
) -> Id {
    let Some(Provider(bytes)) = state::<Provider>(provider) else { return 0 };
    if wide == 0 || high == 0 || bytes.len() < row * high || row < wide * bpp / 8 || !matches!(bpp, 8 | 32) {
        return 0;
    }
    let spp = bpp / 8;
    let (alpha, little) = (info & 0x1F, info & 0x7000 == 0x2000);
    let mut pixels = Vec::with_capacity(wide * high * spp);
    for px in (0..high).flat_map(|y| bytes[y * row..y * row + wide * spp].chunks_exact(spp)) {
        if spp == 1 {
            pixels.push(px[0]);
            continue;
        }
        let mut p = [px[0], px[1], px[2], px[3]];
        if little {
            p.reverse();
        }
        if matches!(alpha, 2 | 4 | 6) {
            p.rotate_left(1); // alpha first
        }
        if matches!(alpha, 0 | 5 | 6) {
            p[3] = 255;
        }
        pixels.extend_from_slice(&p);
    }
    let obj = new_of("NSBitmapImageRep");
    set_state(obj, Bitmap { pixels, wide, high, row: wide * spp, format: if matches!(alpha, 3 | 4) { 2 } else { 0 } });
    obj
}
extern "C" fn cg_image_part(image: Id, part: super::Rect) -> Id {
    let Some(b) = bitmap(image) else { return 0 };
    let clamp = |v: f64, max: usize| (v.max(0.0) as usize).min(max);
    let (x0, y0) = (clamp(part.origin.x, b.wide), clamp(part.origin.y, b.high));
    let (x1, y1) = (clamp(part.origin.x + part.size.w, b.wide), clamp(part.origin.y + part.size.h, b.high));
    if x1 <= x0 || y1 <= y0 {
        return 0;
    }
    let spp = b.row / b.wide;
    let pixels = (y0..y1).flat_map(|y| b.pixels[y * b.row + x0 * spp..y * b.row + x1 * spp].iter().copied()).collect();
    let obj = new_of("NSBitmapImageRep");
    set_state(obj, Bitmap { pixels, wide: x1 - x0, high: y1 - y0, row: (x1 - x0) * spp, format: b.format });
    obj
}
extern "C" fn cg_image_copy(image: Id, _space: Id) -> Id {
    retain(image)
}
extern "C" fn cg_image_wide(image: Id) -> usize {
    bitmap(image).map_or(0, |b| b.wide)
}
extern "C" fn cg_image_high(image: Id) -> usize {
    bitmap(image).map_or(0, |b| b.high)
}
extern "C" fn cg_image_is_mask(_image: Id) -> bool {
    false
}
/// The picture around it has the size that counts.
extern "C" fn rep_set_size(_this: Id, _: Sel, _size: Size) {}
extern "C" fn rep_init_cg(this: Id, _: Sel, image: Id) -> Id {
    release(this);
    retain(image)
}
extern "C" fn image_init_cg(this: Id, _: Sel, picture: Id, size: Size) -> Id {
    let size = if size.w > 0.0 { size } else { Size { w: cg_image_wide(picture) as f64, h: cg_image_high(picture) as f64 } };
    set_state(this, Image { size, reps: if picture == 0 { Vec::new() } else { vec![retain(picture)] } });
    this
}
extern "C" fn image_cg(this: Id, _: Sel, _rect: usize, _context: Id, _hints: Id) -> Id {
    image(this).reps.first().copied().unwrap_or(0)
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    macro_rules! table {
        ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
    }
    table! {
        "_CGColorSpaceCreateWithName" => colour_space, "_CGColorSpaceRelease" => drop_object, "_CGDataProviderCreateWithData" => provider_with_data,
        "_CGDataProviderCreateWithCFData" => provider_with_cf_data, "_CGDataProviderRelease" => drop_object, "_CGImageCreate" => cg_image,
        "_CGImageCreateWithImageInRect" => cg_image_part, "_CGImageCreateCopyWithColorSpace" => cg_image_copy, "_CGImageRelease" => drop_object,
        "_CGImageGetWidth" => cg_image_wide, "_CGImageGetHeight" => cg_image_high, "_CGImageIsMask" => cg_image_is_mask,
    }
}

#[cfg(test)]
mod tests {
    /// Qt's own pixels (premultiplied, alpha in the top byte of a little-endian word) arrive as RGBA.
    #[test]
    fn qt_pixels() {
        crate::objc::foundation::init();
        super::install();
        let px = 0x80402010u32.to_le_bytes();
        let provider = provider_with_data(0, px.as_ptr(), 4, None);
        let image = cg_image(1, 1, 8, 32, 4, 0, 2 | 0x2000, provider, 0, false, 0);
        assert_eq!(bitmap(image).unwrap().pixels, [0x40, 0x20, 0x10, 0x80]);
        assert_eq!(cg_image(2, 1, 8, 32, 8, 0, 2, provider, 0, false, 0), 0, "too little data");
    }

    use super::*;

    #[test]
    fn rgba_unpremultiplies_and_reorders() {
        let b = Bitmap { pixels: vec![64, 0, 0, 128, 9, 1, 2, 3], wide: 2, high: 1, row: 8, format: 0 };
        assert_eq!(rgba(&b), vec![127, 0, 0, 128, 255, 85, 170, 3]);
        let first = Bitmap { pixels: vec![255, 1, 2, 3], wide: 1, high: 1, row: 4, format: 1 | 2 };
        assert_eq!(rgba(&first), vec![1, 2, 3, 255]);
    }
}

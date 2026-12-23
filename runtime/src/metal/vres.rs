//! Render-scale virtualisation (Phase 7): Roblox renders its 3D scene at `STARLIGHT_RENDER_SCALE` (0.25..1) of the
//! screen while its UI stays at native size. Roblox ties scene size to UI layout size (both in points), so instead of
//! reporting a Retina screen we shrink its screen-derived render targets behind its back:
//! - every render target sized screen/2ⁿ (n ≤ 5: scene, half-res effects, bloom chain; shader-written textures n ≤ 2,
//!   e.g. the full-size AO a compute pass writes) is created at scale·screen/2ⁿ,
//!   so the 2:1 relations between them hold; Roblox still sees the full size (`texture.width`);
//! - passes into such targets get Roblox's viewports and scissors scaled (`encode.rs`);
//! - their `Globals` constant block (buffer slot 0, `invViewportWH` at 800 = 1/screen) and post-effect block (slot 1,
//!   `TextureSize` = w, h, 1/w, 1/h of the source) are bound as patched copies with the real sizes, so
//!   gl_FragCoord-based lookups and texel offsets match the smaller targets; Roblox's own buffers are not written;
//! - compute dispatches that touch such textures are scaled.
//!
//! The final drawable pass samples the small scene with normalised UVs, so `upscale` (FSR 1 / DLSS) takes over.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The scene's fraction of the screen (1 = off).
pub fn scale() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| std::env::var("STARLIGHT_RENDER_SCALE").ok().and_then(|v| v.parse().ok()).map_or(1.0, |s: f32| s.clamp(0.25, 1.0)))
}

/// The drawable (swapchain) size, as w << 32 | h.
static SCREEN: AtomicU64 = AtomicU64::new(0);

pub fn set_screen(w: u32, h: u32) {
    let old = SCREEN.swap((w as u64) << 32 | h as u64, Relaxed);
    if super::objects::debug() && old != ((w as u64) << 32 | h as u64) {
        eprintln!("starlight-rt: vres: screen {}x{} -> {w}x{h} (scale {})", old >> 32, old as u32, scale());
    }
}
fn screen() -> (u32, u32) {
    let s = SCREEN.load(Relaxed);
    ((s >> 32) as u32, s as u32)
}

/// Real size for a new render target of `w`×`h` (`usage`: MTLTextureUsage), when it is screen-derived.
pub fn shrink(w: u32, h: u32, usage: u64) -> Option<(u32, u32)> {
    let r = scale();
    let (sw, sh) = screen();
    if r >= 1.0 || sw == 0 {
        return None;
    }
    // Render targets down to 1/32 (bloom chain); shader-written ones down to 1/4 (AO output; not the 1/32 light grid).
    let max = if usage & 4 != 0 { 5 } else if usage & 2 != 0 { 2 } else { return None };
    let n = (0..=max).find(|&n| w == (sw >> n).max(1) && h == (sh >> n).max(1))?;
    let real = sized((sw, sh), r, n);
    if super::objects::debug() {
        eprintln!("starlight-rt: vres: target {w}x{h} (screen/{}, usage {usage:#x}) made {}x{}", 1 << n, real.0, real.1);
    }
    Some(real)
}
fn sized((sw, sh): (u32, u32), r: f32, n: u32) -> (u32, u32) {
    (((sw as f32 * r).round() as u32 >> n).max(1), ((sh as f32 * r).round() as u32 >> n).max(1))
}

/// If `cb` (at least 816 bytes) is Roblox's `Globals` for this screen, the `invViewportWH` it needs in a scaled pass.
pub fn globals(cb: *const u8) -> Option<[f32; 2]> {
    let r = scale();
    let (sw, sh) = screen();
    if r >= 1.0 || sw == 0 {
        return None;
    }
    let inv = unsafe { std::ptr::read_unaligned(cb.add(800).cast::<[f32; 2]>()) };
    let close = |a: f32, b: f32| (a - b).abs() <= b * 1e-5;
    if !close(inv[0], 1.0 / sw as f32) || !close(inv[1], 1.0 / sh as f32) {
        return None;
    }
    let (rw, rh) = sized((sw, sh), r, 0);
    Some([1.0 / rw as f32, 1.0 / rh as f32])
}

/// A screen-derived size: (Roblox's, real).
type Sized = ((f32, f32), (f32, f32));

/// Screen-derived sizes for n = 0..=5.
fn sizes() -> Option<Vec<Sized>> {
    let r = scale();
    let (sw, sh) = screen();
    if r >= 1.0 || sw == 0 {
        return None;
    }
    Some((0..=5).map(|n| (((sw >> n).max(1) as f32, (sh >> n).max(1) as f32), { let (w, h) = sized((sw, sh), r, n); (w as f32, h as f32) })).collect())
}

/// Whether a post-effect block (Roblox's `CB1`, 288 bytes) starts with a screen-derived `TextureSize` (w, h, 1/w, 1/h).
pub fn is_post(first: [f32; 4]) -> bool {
    is_texture_size(first) && sizes().is_some_and(|s| s.iter().any(|(v, _)| first[0] == v.0 && first[1] == v.1))
}
/// The same for a picture of any size.
pub fn is_texture_size([w, h, iw, ih]: [f32; 4]) -> bool {
    w >= 1.0 && h >= 1.0 && (iw * w - 1.0).abs() < 1e-4 && (ih * h - 1.0).abs() < 1e-4
}

/// In a post-effect block, every float pair that is a screen-derived size or inverse size becomes the real one
/// (`TextureSize` first, and Params that carry sizes, e.g. the AO pass's 1/half and 1/full).
pub fn patch_post(cb: &mut [f32]) {
    if let Some(sizes) = sizes() {
        patch_pairs(cb, &sizes);
    }
}
fn patch_pairs(cb: &mut [f32], sizes: &[Sized]) {
    let close = |a: f32, b: f32| (a - b).abs() <= b.abs() * 1e-5;
    for i in (0..cb.len() - 1).step_by(2) {
        for (v, real) in sizes {
            if cb[i] == v.0 && cb[i + 1] == v.1 {
                (cb[i], cb[i + 1]) = *real;
                break;
            } else if close(cb[i], 1.0 / v.0) && close(cb[i + 1], 1.0 / v.1) {
                (cb[i], cb[i + 1]) = (1.0 / real.0, 1.0 / real.1);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_keep_halving() {
        assert_eq!(super::sized((2560, 1440), 0.5, 0), (1280, 720));
        assert_eq!(super::sized((2560, 1440), 0.5, 1), (640, 360));
        assert_eq!(super::sized((2560, 1440), 2.0 / 3.0, 0), (1707, 960));
        assert_eq!(super::sized((2560, 1440), 2.0 / 3.0, 5), (53, 30));
    }

    #[test]
    fn texture_sizes() {
        assert!(super::is_texture_size([1707.0, 960.0, 1.0 / 1707.0, 1.0 / 960.0]));
        assert!(!super::is_texture_size([1.0, 0.0, 1.0, 0.0]) && !super::is_texture_size([f32::NAN; 4]) && !super::is_texture_size([2.0, 2.0, 1.0, 1.0]));
    }

    #[test]
    fn post_block_pairs() {
        let sizes = [((2560.0, 1440.0), (1280.0, 720.0)), ((1280.0, 720.0), (640.0, 360.0))];
        let mut cb = [2560.0, 1440.0, 1.0 / 2560.0, 1.0 / 1440.0, 1.0, 1.0, 0.0, 0.0, 1.0 / 1280.0, 1.0 / 720.0, 0.5, 2.0];
        super::patch_pairs(&mut cb, &sizes);
        assert_eq!(cb, [1280.0, 720.0, 1.0 / 1280.0, 1.0 / 720.0, 1.0, 1.0, 0.0, 0.0, 1.0 / 640.0, 1.0 / 360.0, 0.5, 2.0]);
    }
}

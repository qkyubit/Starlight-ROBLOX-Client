//! Frame generation, on with `STARLIGHT_FRAMEGEN=1`: a made-up picture halfway between every two frames Roblox draws
//! (DLSS Frame Generation, `dlss::generate`), shown by `pacer`. It needs a temporal upscaler, whose depth and motion vectors it shares.
//! Every frame waits half a frame for its turn, so this is off unless the player asks for it. Roblox is told of a screen with
//! half the refresh rate (`appkit::refresh_rate`), so it draws every other frame of the real one.

use super::dlss::{self, Frames};
use super::gpu::{self, Gpu, call};
use super::objects::{self, Texture};
use super::temporal;
use super::vk::*;
use crate::objc::{Id, release};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub fn enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| std::env::var("STARLIGHT_FRAMEGEN").is_ok_and(|v| v == "1") && super::enabled())
}

/// This GPU and driver can do it, as far as we know yet.
static WORKS: AtomicBool = AtomicBool::new(true);
/// Debug: switched off with F10.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Made-up pictures are being shown (whenever there is a game world to make them from).
pub fn on() -> bool {
    enabled() && WORKS.load(Relaxed) && !PAUSED.load(Relaxed)
}
pub fn toggle() -> bool {
    PAUSED.fetch_xor(true, Relaxed) // was it paused? Then it is on now
}

/// Asks the GPU early, off the render thread: an unsuitable one gets its full refresh rate back before a game starts.
pub fn start() {
    if enabled() {
        std::thread::spawn(|| {
            if !dlss::can_generate(gpu::gpu()) {
                eprintln!("starlight-rt: frame generation is off: it needs a GeForce RTX 40 or newer and NVIDIA's library (`starlight dlss`)");
                WORKS.store(false, Relaxed);
            }
        });
    }
}

/// The last frame that had a game world, and that world as it is on the screen, but without the interface.
static WORLD: Mutex<(u64, Id)> = Mutex::new((u64::MAX, 0));

/// Copies the game world out of the drawable, before the interface goes on top (outside a render pass).
pub fn keep_world(g: &Gpu, cmd: usize, drawable: &Texture) {
    let mut w = WORLD.lock().unwrap();
    if objects::texture(w.1).is_none_or(|t| (t.width, t.height, t.format) != (drawable.width, drawable.height, drawable.format)) {
        if w.1 != 0 {
            release(w.1); // freed once the GPU is done with it
        }
        w.1 = super::pacer::picture(drawable.format, drawable.width, drawable.height);
    }
    let Some(t) = objects::texture(w.1) else { return };
    let layers = || ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 };
    let zero = || Offset3D { x: 0, y: 0, z: 0 };
    let all = ImageCopy { src_subresource: layers(), src_offset: zero(), dst_subresource: layers(), dst_offset: zero(), extent: Extent3D { width: t.width, height: t.height, depth: 1 } };
    super::encode::global_barrier(g, cmd);
    call!(g.f, cmd_copy_image(cmd, drawable.image, 1, t.image, 1, 1, &all));
    super::encode::global_barrier(g, cmd);
    w.0 = temporal::frame();
}

/// Debug: how many frames got a picture made, or why not, every 5 s.
fn count(what: &'static str) {
    static COUNTS: Mutex<(Option<std::time::Instant>, std::collections::BTreeMap<&str, u32>)> = Mutex::new((None, std::collections::BTreeMap::new()));
    if objects::debug() {
        let mut c = COUNTS.lock().unwrap();
        *c.1.entry(what).or_default() += 1;
        if c.0.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 5 {
            eprintln!("starlight-rt: frame generation: {:?}", c.1);
            *c = (None, Default::default());
        }
    }
}

/// What the last frames were: (frame that had a picture made from it, size, frames of that size in a row).
static LAST: Mutex<(u64, (u32, u32), u32)> = Mutex::new((u64::MAX, (0, 0), 0));

/// Makes the picture between the last frame and `shown` (this one, finished but for the overlay) in `out`. Returns it and the
/// world it was made with; None when this frame has no game world (menus, loading) or a window is being resized.
pub fn make<'a>(g: &Gpu, cmd: usize, shown: &Texture, out: &'a Texture) -> Option<(&'a Texture, &'static Texture)> {
    let frame = temporal::frame();
    let size = (shown.width, shown.height);
    let mut last = LAST.lock().unwrap();
    last.2 = if last.1 == size { last.2 + 1 } else { 0 };
    last.1 = size;
    let world = *WORLD.lock().unwrap();
    let Some(world) = objects::texture(world.1).filter(|t| world.0 == frame && (t.width, t.height) == size) else {
        count("no game world");
        return None;
    };
    let (Some(t), Some(previous)) = (temporal::inputs(), temporal::previous_camera()) else {
        count("no motion vectors or camera");
        return None;
    };
    if last.2 < 10 {
        return None; // starting takes DLSS a while: not for every size a dragged window passes through
    }
    let reset = t.reset || last.0.wrapping_add(1) != frame;
    gpu::marks::step(g, cmd, gpu::marks::GAME, || format!("DLSS frame generation (frame {frame}{})", if reset { ", starting over" } else { "" }));
    super::encode::global_barrier(g, cmd);
    if !dlss::generate(g, cmd, &Frames { shown, world, depth: t.depth, motion: t.motion, camera: t.camera, previous: previous.unwrap_or(t.camera), reset }, out) {
        WORKS.store(false, Relaxed);
        return None;
    }
    super::encode::global_barrier(g, cmd);
    last.0 = frame;
    count(if reset { "started over" } else { "made" });
    (!reset).then_some((out, world)) // after a reset it is only a copy
}

/// Roblox's projection has no far plane.
pub const FAR: f32 = 100_000.0;

/// The camera as frame generation wants it, taken apart from `ViewProjection` (row-major, `clip = m · p`).
/// The matrices here are for row vectors (`clip = p · m`), stored row by row.
pub struct Camera {
    pub view_to_clip: [f32; 16],
    pub clip_to_view: [f32; 16],
    pub clip_to_prev: [f32; 16],
    pub prev_to_clip: [f32; 16],
    pub position: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub forward: [f32; 3],
    pub near: f32,
    /// Vertical, radians.
    pub fov: f32,
    pub aspect: f32,
}

fn transpose(m: &[f32; 16]) -> [f32; 16] {
    std::array::from_fn(|i| m[i % 4 * 4 + i / 4])
}

impl Camera {
    pub fn new(m: &[f32; 16], previous: &[f32; 16]) -> Camera {
        const SAME: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        // Rows: x scale · right, y scale · up, (0, near), forward; the last column moves the camera to the origin.
        let axis = |row: usize| {
            let v = [m[row * 4], m[row * 4 + 1], m[row * 4 + 2]];
            let len = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
            (v.map(|x| x / len), len, m[row * 4 + 3] / len)
        };
        let ((right, x, dx), (up, y, dy), (forward, w, dw)) = (axis(0), axis(1), axis(3));
        let near = m[11];
        let view_to_clip = [x, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, 0.0, near, 0.0, 0.0, w, 0.0];
        let to_prev = temporal::inverse(m).map_or(SAME, |i| temporal::mul(previous, &i));
        Camera {
            view_to_clip: transpose(&view_to_clip),
            clip_to_view: transpose(&temporal::inverse(&view_to_clip).unwrap_or(SAME)),
            clip_to_prev: transpose(&to_prev),
            prev_to_clip: transpose(&temporal::inverse(&to_prev).unwrap_or(SAME)),
            position: std::array::from_fn(|i| -(right[i] * dx + up[i] * dy + forward[i] * dw)),
            right,
            up,
            forward,
            near,
            fov: 2.0 * (w / y).atan(),
            aspect: y / x,
        }
    }
}

/// `--framegen <out.ppm>`: a camera moving past a patterned wall, a disc moving the other way and an interface that stays put. Prints
/// how far the generated pictures are from the true halfway ones (dB, higher is closer), beside simply mixing the two
/// frames, and the GPU cost. Writes the last picture to `out`.
pub fn selftest(out_path: &str) -> Result<(), String> {
    super::headless(&[c"STARLIGHT_FRAMEGEN"]);
    let g = gpu::gpu();
    const W: u32 = 1280;
    const H: u32 = 720;
    /// Pixels a frame.
    const PAN: f32 = 14.0;
    const DISC: f32 = -10.0;
    /// Reverse-Z depths: near plane 0.1 over the distance (wall 40, disc 10).
    const WALL_Z: f32 = 0.1 / 40.0;
    const DISC_Z: f32 = 0.1 / 10.0;
    let texture = |format, w, h| objects::texture(temporal::storage_texture(format, w, h)).ok_or("no texture");
    let make = |w: u32, h: u32| -> Result<[&'static Texture; 5], &str> { Ok([texture(80, w, h)?, texture(80, w, h)?, texture(55, w / 2, h / 2)?, texture(115, w / 2, h / 2)?, texture(80, w, h)?]) };
    let [shown, world, depth, motion, out] = make(W, H)?;
    let in_disc = |x: f32, y: f32, n: f32| (x - 700.0 - DISC * n).hypot(y - 360.0) < 110.0;
    let scene = |x: f32, y: f32, n: f32| -> [f32; 3] {
        if in_disc(x, y, n) {
            let (u, v) = (x - DISC * n, y);
            return [220.0 + 30.0 * (u * 0.21).sin(), 90.0 + 60.0 * (v * 0.17 + u * 0.05).sin(), 40.0];
        }
        let u = x - PAN * n;
        let brick = if (u.rem_euclid(64.0) < 4.0) || (y.rem_euclid(32.0) < 3.0) { 0.45 } else { 1.0 };
        [(110.0 + 50.0 * (u * 0.05).sin() + 25.0 * (u * 0.31 + y * 0.2).sin()) * brick, (120.0 + 40.0 * (y * 0.06).sin()) * brick, (140.0 + 60.0 * (u * 0.023 + y * 0.03).sin()) * brick]
    };
    // An opaque panel with fine "text", and a half see-through one.
    let ui = |x: f32, y: f32| -> Option<([f32; 3], f32)> {
        if (40.0..360.0).contains(&x) && (40.0..140.0).contains(&y) {
            let ink = (x as i32 / 3 + y as i32 / 5 * 7) % 4 == 0 && y as i32 / 12 % 2 == 0;
            return Some((if ink { [255.0; 3] } else { [25.0, 27.0, 32.0] }, 1.0));
        }
        ((900.0..1240.0).contains(&x) && (560.0..690.0).contains(&y)).then_some(([20.0; 3], 0.5))
    };
    let picture = |n: f32, with_ui: bool| -> Vec<[f32; 3]> {
        (0..W * H).map(|i| {
            let (x, y) = ((i % W) as f32 + 0.5, (i / W) as f32 + 0.5);
            let c = scene(x, y, n);
            match ui(x, y).filter(|_| with_ui) {
                Some((u, a)) => std::array::from_fn(|k| c[k] + (u[k] - c[k]) * a),
                None => c,
            }
        }).collect()
    };
    let put = |t: &Texture, bytes: &[u8]| {
        let r = objects::Region { x: 0, y: 0, z: 0, w: t.width as u64, h: t.height as u64, d: 1 };
        super::encode::upload(g, t, r, 0, 0, bytes.as_ptr(), bytes.len() as u64 / t.height as u64, 0);
    };
    let bgra = |p: &[[f32; 3]]| -> Vec<u8> { p.iter().flat_map(|c| [c[2], c[1], c[0], 255.0].map(|v| v.round() as u8)).collect() };
    let half = |v: f32| -> u16 { if v == 0.0 { 0 } else { let b = v.to_bits(); ((b >> 16 & 0x8000) + (((b >> 23 & 0xff) + 15 - 127) << 10) + (b >> 13 & 0x3ff)) as u16 } };
    // The camera slides left, so the wall (distance 40) moves right by PAN pixels a frame.
    let camera = |n: f32| -> [f32; 16] {
        [0.8, 0.0, 0.0, n * PAN / W as f32 * 2.0 * 40.0, 0.0, 1.42, 0.0, 0.0, 0.0, 0.0, 0.0, 0.1, 0.0, 0.0, 1.0, 0.0]
    };
    let read = || {
        let b = objects::make_buffer(g, (W * H * 4) as u64, 0x2, true);
        let region = BufferImageCopy {
            image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_extent: Extent3D { width: W, height: H, depth: 1 },
            ..unsafe { std::mem::zeroed() }
        };
        super::encode::immediate(g, |cmd| call!(g.f, cmd_copy_image_to_buffer(cmd, out.image, 1, b.buf, 1, &region)));
        unsafe { std::slice::from_raw_parts(b.ptr, (W * H * 4) as usize) }.to_vec()
    };
    // (part of the picture, is this pixel in it) at half a frame before `n`.
    type Part<'a> = (&'a str, &'a dyn Fn(f32, f32, f32) -> bool);
    let parts: [Part; 4] = [
        ("wall", &|x, y, n| ui(x, y).is_none() && !in_disc(x, y, n + 1.5) && !in_disc(x, y, n - 1.5)),
        ("disc", &|x, y, n| in_disc(x, y, n)),
        ("panel", &|x, y, _| ui(x, y).is_some_and(|u| u.1 == 1.0)),
        ("see-through panel", &|x, y, _| ui(x, y).is_some_and(|u| u.1 < 1.0)),
    ];
    let db = |error: f64, n: u32| 10.0 * (255.0f64.powi(2) * n as f64 / error.max(1e-9)).log10();
    let mut failed = false;
    for (what, sign) in [("generated", 1.0), ("motion flipped", -1.0)] {
        for i in 0..8 {
            let n = i as f32;
            put(shown, &bgra(&picture(n, true)));
            put(world, &bgra(&picture(n, false)));
            let (mut m, mut d) = (Vec::new(), Vec::new());
            for p in 0..W * H / 4 {
                let near = in_disc(((p % (W / 2)) as f32 + 0.5) * 2.0, ((p / (W / 2)) as f32 + 0.5) * 2.0, n);
                m.extend([half(-sign * if near { DISC } else { PAN } / 2.0), 0, 0, 0].map(u16::to_le_bytes).as_flattened());
                d.extend((if near { DISC_Z } else { WALL_Z }).to_le_bytes());
            }
            put(motion, &m);
            put(depth, &d);
            let mut ok = false;
            super::encode::immediate(g, |cmd| ok = dlss::generate(g, cmd, &Frames { shown, world, depth, motion, camera: camera(n), previous: camera(n - 1.0), reset: i == 0 }, out));
            if !ok {
                return Err(format!("{what}: frame {i} failed"));
            }
        }
        let got = read();
        let (truth, a, b) = (picture(6.5, true), picture(6.0, true), picture(7.0, true));
        let mut line = format!("{what}:");
        for (part, inside) in parts {
            let (mut e, mut mixed, mut count) = (0.0, 0.0, 0);
            for p in 0..(W * H) as usize {
                let (x, y) = ((p as u32 % W) as f32 + 0.5, (p as u32 / W) as f32 + 0.5);
                if inside(x, y, 6.5) {
                    count += 3;
                    for c in 0..3 {
                        e += (got[p * 4 + 2 - c] as f64 - truth[p][c] as f64).powi(2);
                        mixed += ((a[p][c] + b[p][c]) as f64 / 2.0 - truth[p][c] as f64).powi(2);
                    }
                }
            }
            line += &format!(" {part} {:.1} dB (mixing {:.1});", db(e, count), db(mixed, count));
            failed |= sign > 0.0 && db(e, count) < db(mixed, count) + 3.0 && db(e, count) < 35.0;
        }
        println!("{line}");
        if sign > 0.0 {
            let rgb: Vec<u8> = got.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
            std::fs::write(out_path, [format!("P6\n{W} {H}\n255\n").into_bytes(), rgb].concat()).map_err(|e| e.to_string())?;
        }
    }
    for (w, h) in [(1920, 1080), (2560, 1440)] {
        let [shown, world, depth, motion, out] = make(w, h)?;
        let run = |n: u32| {
            let (mut cpu, start) = (std::time::Duration::ZERO, std::time::Instant::now());
            for _ in 0..n {
                super::encode::immediate(g, |cmd| {
                    let t = std::time::Instant::now();
                    dlss::generate(g, cmd, &Frames { shown, world, depth, motion, camera: camera(1.0), previous: camera(0.0), reset: false }, out);
                    cpu += t.elapsed();
                });
            }
            ((start.elapsed() - cpu).as_secs_f64() * 1e3 / n as f64, cpu.as_secs_f64() * 1e3 / n as f64)
        };
        run(20);
        let (gpu_ms, cpu_ms) = run(200);
        println!("{w}x{h}: {gpu_ms:.2} ms a picture on the GPU, {cpu_ms:.3} ms on the CPU");
    }
    if failed { Err("a generated picture is no better than mixing the two frames".into()) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_from_view_projection() {
        // Looking along +x from (5, 2, 3), y up: right is -z here (left-handed view), 90° high, 2:1 wide.
        let m = [0.0, 0.0, -0.5, 1.5, 0.0, 1.0, 0.0, -2.0, 0.0, 0.0, 0.0, 0.1, 1.0, 0.0, 0.0, -5.0];
        let c = Camera::new(&m, &m);
        let close = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4);
        assert!(close(&c.position, &[5.0, 2.0, 3.0]), "{:?}", c.position);
        assert!(close(&c.forward, &[1.0, 0.0, 0.0]) && close(&c.right, &[0.0, 0.0, -1.0]) && close(&c.up, &[0.0, 1.0, 0.0]));
        assert!(close(&[c.fov, c.aspect, c.near], &[std::f32::consts::FRAC_PI_2, 2.0, 0.1]));
        // Nothing moved: the reprojection is the identity.
        assert!(c.clip_to_prev.iter().enumerate().all(|(i, v)| (v - if i % 5 == 0 { 1.0 } else { 0.0 }).abs() < 1e-3), "{:?}", c.clip_to_prev);
    }
}

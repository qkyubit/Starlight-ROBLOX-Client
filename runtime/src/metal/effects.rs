//! Visual effects (FEATURES.md Phase 8): one compute pass that regrades Roblox's picture. A profile applies either to
//! the game world (the scene texture, after the upscaler, before Roblox draws its UI over it: `world`) or to the whole
//! frame (the swapchain image, before our overlay: `screen`). The launcher owns the profiles; it sends the one in use
//! at start (`STARLIGHT_EFFECTS`) and whenever it changes (control socket, `{"effects": …}`), as
//! `{"menus": bool, "values": {"saturation": 20, …}}`: percent, hue in degrees, missing or 0 = neutral. With
//! everything neutral nothing runs.
//!
//! `bloom` and `bloom_threshold` are no part of that pass: they change the bloom Roblox itself draws. Its shaders read
//! strength and threshold from the post-effect constants, and `encode.rs` binds a changed copy of those.

use super::gpu::{self, Gpu, call};
use super::objects::{Texture, texture};
use super::temporal;
use super::vk::*;
use crate::objc::*;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock};

/// The sliders, in the order of the shader's push constants (which take their names from here).
const KEYS: [&str; 17] = [
    "saturation", "vibrance", "temperature", "tint", "hue", "sepia", "black_white",
    "brightness", "contrast", "gamma", "shadows", "highlights",
    "vignette", "grain", "fringes", "sharpen", "glow",
];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    /// The whole frame, menus and buttons included; false = the game world only.
    menus: bool,
    v: [f32; KEYS.len()],
}

/// None: no profile, or a neutral one.
static LOOK: LazyLock<Mutex<Option<Look>>> =
    LazyLock::new(|| Mutex::new(from_env().as_ref().and_then(parse)));

fn from_env() -> Option<serde_json::Value> {
    serde_json::from_str(&std::env::var("STARLIGHT_EFFECTS").ok()?).ok()
}

const BLOOM_KEYS: [&str; 2] = [
    "bloom",
    "bloom_threshold",
];
/// Factors for Roblox's bloom strength and threshold (two `f32`).
static BLOOM: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(pack(from_env().map_or([1.0; 2], |v| bloom_of(&v)))));

/// -100 % = 0, neutral = 1, 100 % = 4 times Roblox's value.
fn bloom_of(v: &serde_json::Value) -> [f32; 2] {
    BLOOM_KEYS.map(|k| v["values"][k].as_f64().unwrap_or(0.0) as f32 / 100.0).map(|x| x.clamp(-1.0, 1.0)).map(|x| if x < 0.0 { 1.0 + x } else { 1.0 + 3.0 * x })
}
fn pack([a, b]: [f32; 2]) -> u64 {
    (a.to_bits() as u64) << 32 | b.to_bits() as u64
}
/// None: Roblox's bloom stays as it is.
pub fn bloom() -> Option<[f32; 2]> {
    let v = BLOOM.load(Relaxed);
    (v != pack([1.0; 2])).then(|| [f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)])
}
/// In a copy of a post-effect block (Roblox's `CB1`): its `Bloom` is at byte 176, strength and threshold first.
pub fn patch_bloom(block: &mut [f32], by: [f32; 2]) {
    static SEEN: Mutex<[f32; 4]> = Mutex::new([0.0; 4]);
    let now = [block[44], block[45], by[0], by[1]];
    if super::debug() && now[..2] != [0.0; 2] && std::mem::replace(&mut *SEEN.lock().unwrap(), now) != now {
        eprintln!("starlight-rt: bloom: Roblox's strength {} and threshold {}, times {} and {}", now[0], now[1], by[0], by[1]);
    }
    block[44] *= by[0];
    block[45] *= by[1];
}

fn parse(v: &serde_json::Value) -> Option<Look> {
    let look = Look {
        menus: v["menus"].as_bool().unwrap_or(false),
        v: KEYS.map(|k| v["values"][k].as_f64().unwrap_or(0.0) as f32 / if k == "hue" { 180.0 } else { 100.0 }).map(|x| x.clamp(-1.0, 1.0)),
    };
    look.v.iter().any(|&x| x != 0.0).then_some(look)
}

/// A new profile from the launcher.
pub fn set(v: &serde_json::Value) {
    *LOOK.lock().unwrap() = parse(v);
    BLOOM.store(pack(bloom_of(v)), Relaxed);
}
fn look(menus: bool) -> Option<Look> {
    LOOK.lock().unwrap().filter(|l| l.menus == menus)
}
/// The game world alone is regraded: the scene must be found at native size too (`upscale::seen`).
pub fn wants_scene() -> bool {
    look(false).is_some()
}

/// Brights of an eighth of the size, then blurred along x and y (`dir` 0 = the first step).
const GLOW: &str = "#version 450
layout(local_size_x=8, local_size_y=8) in;
layout(set=0, binding=0) uniform sampler2D src;
layout(set=0, binding=1, rgba16f) uniform writeonly image2D dst;
layout(push_constant) uniform P { vec2 dir; } pc;
void main() {
  ivec2 p = ivec2(gl_GlobalInvocationID.xy), size = imageSize(dst);
  if (any(greaterThanEqual(p, size))) return;
  vec2 uv = (vec2(p) + 0.5) / vec2(size);
  vec3 c = vec3(0.0);
  if (pc.dir == vec2(0.0)) {
    for (int y = 0; y < 4; y++) for (int x = 0; x < 4; x++) {
      vec3 s = textureLod(src, (vec2(p) + (vec2(x, y) + 0.5) / 4.0) / vec2(size), 0.0).rgb;
      float l = max(s.r, max(s.g, s.b));
      c += s * smoothstep(0.55, 1.0, l) / 16.0;
    }
  } else {
    float sum = 0.0;
    for (int i = -12; i <= 12; i++) {
      float w = exp(-float(i * i) / 50.0);
      c += w * textureLod(src, uv + pc.dir * float(i) / vec2(size), 0.0).rgb;
      sum += w;
    }
    c /= sum;
  }
  imageStore(dst, p, vec4(c, 1.0));
}
";

/// The regrade itself. Works on the picture as displayed (gamma-encoded), as photo editors' sliders do.
const GRADE: &str = "
layout(local_size_x=8, local_size_y=8) in;
layout(set=0, binding=0) uniform sampler2D src;
layout(set=0, binding=1) uniform sampler2D glowing;
layout(set=0, binding=2, rgba16f) uniform writeonly image2D dst;
float luma(vec3 c) { return dot(c, vec3(0.2126, 0.7152, 0.0722)); }
vec3 at(vec2 uv) {
  if (pc.fringes == 0.0) return textureLod(src, uv, 0.0).rgb;
  vec2 d = uv - 0.5;
  d *= dot(d, d) * pc.fringes * 0.03;
  return vec3(textureLod(src, uv - d, 0.0).r, textureLod(src, uv, 0.0).g, textureLod(src, uv + d, 0.0).b);
}
float noise(uvec3 v) {
  v = v * 1664525u + 1013904223u;
  v.x += v.y * v.z; v.y += v.z * v.x; v.z += v.x * v.y;
  v ^= v >> 16u;
  v.x += v.y * v.z;
  return float(v.x) / 4294967295.0;
}
void main() {
  ivec2 p = ivec2(gl_GlobalInvocationID.xy), size = imageSize(dst);
  if (any(greaterThanEqual(p, size))) return;
  vec2 px = 1.0 / vec2(size), uv = (vec2(p) + 0.5) * px;
  vec3 c = at(uv);
  if (pc.sharpen > 0.0) {
    vec3 n = at(uv - vec2(0.0, px.y)), s = at(uv + vec2(0.0, px.y)), w = at(uv - vec2(px.x, 0.0)), e = at(uv + vec2(px.x, 0.0));
    vec3 lo = min(c, min(min(n, s), min(w, e))), hi = max(c, max(max(n, s), max(w, e)));
    vec3 over = (hi - lo) * 0.25 * pc.sharpen; // how far past its neighbours a pixel may go: no visible halos
    c = clamp(c + (c - (n + s + w + e) * 0.25) * 2.0 * pc.sharpen, lo - over, hi + over);
  }
  if (pc.glow > 0.0) c += (1.0 - min(c, 1.0)) * min(textureLod(glowing, uv, 0.0).rgb * 1.5 * pc.glow, 1.0);

  // Light.
  c = clamp(c * exp2(0.5 * pc.brightness), 0.0, 1.0);
  c = pow(c, vec3(exp2(-pc.gamma)));
  c = pc.contrast > 0.0 ? mix(c, c * c * (3.0 - 2.0 * c), pc.contrast) : mix(c, vec3(0.5), -0.5 * pc.contrast);
  float l = luma(c), dark = 1.0 - l;
  c *= exp2(pc.shadows * dark * dark * dark + 0.4 * pc.highlights * l * l * l);

  // Colour.
  c = mix(c, vec3(luma(c)), pc.black_white);
  if (pc.hue != 0.0) {
    float a = pc.hue * 3.14159265;
    vec3 k = vec3(0.57735027);
    c = c * cos(a) + cross(k, c) * sin(a) + k * dot(k, c) * (1.0 - cos(a));
  }
  l = luma(c);
  c = mix(vec3(l), c, 1.0 + pc.saturation);
  float strong = max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b));
  c = max(mix(vec3(l), c, 1.0 + pc.vibrance * (1.0 - clamp(strong, 0.0, 1.0))), 0.0);
  if (pc.temperature != 0.0 || pc.tint != 0.0) {
    l = luma(c);
    c *= vec3(1.0 + 0.2 * pc.temperature, 1.0, 1.0 - 0.2 * pc.temperature) * vec3(1.0 + 0.1 * pc.tint, 1.0 - 0.1 * pc.tint, 1.0 + 0.1 * pc.tint);
    c *= l / max(luma(c), 1e-4); // the same brightness as before
  }
  c = mix(c, min(c * mat3(0.393, 0.769, 0.189, 0.349, 0.686, 0.168, 0.272, 0.534, 0.131), 1.0), pc.sepia);

  // Film.
  vec2 d = uv - 0.5;
  c *= 1.0 - pc.vignette * smoothstep(0.08, 0.5, dot(d, d));
  if (pc.grain > 0.0) {
    uint cell = uint(max(1.0, round(float(size.y) / 1080.0)));
    c += (noise(uvec3(uvec2(p) / cell, uint(pc.time))) - 0.5) * 0.25 * pc.grain * (1.0 - 0.6 * luma(c));
  }
  imageStore(dst, p, vec4(clamp(c, 0.0, 1.0), textureLod(src, uv, 0.0).a));
}
";

struct Pipes {
    grade: (u64, u64),
    glow: (u64, u64),
    linear: u64,
}
static PIPES: OnceLock<Option<Pipes>> = OnceLock::new();

/// Builds the passes off the render thread, so that the first profile switched on in a game causes no hitch.
pub fn start() {
    std::thread::spawn(|| PIPES.get_or_init(|| build(gpu::gpu())).is_some());
}
fn build(g: &Gpu) -> Option<Pipes> {
    let fields: String = KEYS.iter().map(|k| format!("float {k}; ")).collect();
    let grade = format!("#version 450\nlayout(push_constant) uniform P {{ {fields}float time; }} pc;{GRADE}");
    let sci = SamplerCreateInfo { mag_filter: 1, min_filter: 1, address_mode_u: 2, address_mode_v: 2, address_mode_w: 2, max_lod: 0.0, ..Default::default() };
    let mut linear = 0;
    call!(g.f, create_sampler(g.device, &sci, gpu::null(), &mut linear));
    Some(Pipes {
        grade: temporal::compute(g, "effects", &grade, &[1, 1, 3], 4 * (KEYS.len() as u32 + 1))?,
        glow: temporal::compute(g, "effects-glow", GLOW, &[1, 3], 8)?,
        linear,
    })
}

/// Our textures: the result, and two small ones for the glow.
static TARGETS: Mutex<[Id; 3]> = Mutex::new([0; 3]);

fn dispatch(g: &Gpu, cmd: usize, (pipeline, layout): (u64, u64), sampler: u64, from: &[u64], to: &Texture, push: &[f32]) {
    call!(g.f, cmd_bind_pipeline(cmd, 1, pipeline));
    let info = |image_view: u64| DescriptorImageInfo { sampler, image_view, image_layout: 1 };
    let images: Vec<_> = from.iter().copied().chain([to.view]).map(info).collect();
    let writes: Vec<_> = images.iter().enumerate()
        .map(|(i, p)| WriteDescriptorSet { dst_binding: i as u32, descriptor_count: 1, descriptor_type: if i == from.len() { 3 } else { 1 }, p_image_info: p, ..Default::default() })
        .collect();
    call!(g.f, cmd_push_descriptor_set_khr(cmd, 1, layout, 0, writes.len() as u32, writes.as_ptr()));
    call!(g.f, cmd_push_constants(cmd, layout, 0x20, 0, 4 * push.len() as u32, push.as_ptr().cast()));
    call!(g.f, cmd_dispatch(cmd, to.width.div_ceil(8), to.height.div_ceil(8), 1));
    super::encode::global_barrier(g, cmd);
}

/// `src` regraded, in a texture of ours of the same size (outside a render pass).
fn apply(g: &Gpu, cmd: usize, look: &Look, src: &Texture) -> Option<&'static Texture> {
    let p = PIPES.get_or_init(|| build(g)).as_ref()?;
    let (w, h) = (src.width, src.height);
    let mut t = TARGETS.lock().unwrap();
    if texture(t[0]).is_none_or(|t| (t.width, t.height) != (w, h)) {
        t.iter().filter(|&&old| old != 0).for_each(|&old| release(old)); // freed once the GPU is done with it
        *t = [(w, h), (w.div_ceil(8), h.div_ceil(8)), (w.div_ceil(8), h.div_ceil(8))].map(|(w, h)| temporal::storage_texture(115, w, h));
    }
    let (out, a, b) = (texture(t[0])?, texture(t[1])?, texture(t[2])?);
    super::encode::global_barrier(g, cmd); // the writes to `src` → our reads
    if look.v[16] > 0.0 {
        for (from, to, dir) in [(src.view, &*a, [0.0, 0.0]), (a.view, &*b, [1.0, 0.0]), (b.view, &*a, [0.0, 1.0])] {
            dispatch(g, cmd, p.glow, p.linear, &[from], to, &dir);
        }
    }
    // Grain changes 24 times a second, as film does: at the game's frame rate it would blur into nothing.
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    let time = (START.elapsed().as_secs_f64() * 24.0) as u32 % 100_000;
    let push: Vec<f32> = look.v.iter().copied().chain([time as f32]).collect();
    dispatch(g, cmd, p.grade, p.linear, &[src.view, a.view], out, &push);
    Some(out)
}

/// The scene regraded, if the profile in use is for the game world only.
pub fn world(g: &Gpu, cmd: usize, scene: &Texture) -> Option<&'static Texture> {
    apply(g, cmd, &look(false)?, scene)
}

/// The finished frame regraded in place, if the profile in use includes the menus.
pub fn screen(g: &Gpu, cmd: usize, frame: &Texture) {
    let Some(out) = look(true).and_then(|l| apply(g, cmd, &l, frame)) else { return };
    let layers = || ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 };
    let whole = || [Offset3D { x: 0, y: 0, z: 0 }, Offset3D { x: frame.width as i32, y: frame.height as i32, z: 1 }];
    let b = ImageBlit { src_subresource: layers(), src_offsets: whole(), dst_subresource: layers(), dst_offsets: whole() };
    call!(g.f, cmd_blit_image(cmd, out.image, 1, frame.image, 1, 1, &b, 0)); // converts to the window's format
    super::encode::global_barrier(g, cmd);
}

/// A frame dump (binary PPM), for the self-tests: width, height, pixels.
pub fn read_picture(path: &str) -> Result<(u32, u32, Vec<[u8; 3]>), String> {
    let file = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut head = file.splitn(4, |&b| b == b'\n').take(3).map(|l| String::from_utf8_lossy(l).into_owned());
    let (magic, size) = (head.next().unwrap_or_default(), head.next().unwrap_or_default());
    let (w, h) = size.split_once(' ').and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))).filter(|_| magic == "P6").ok_or("not a frame dump (PPM)")?;
    Ok((w, h, file[file.len() - (w * h * 3) as usize..].as_chunks::<3>().0.to_vec()))
}

/// `--effects <out.ppm> [picture.ppm [{"values": …}]]`: checks each slider's effect on known colours and prints the GPU
/// cost at 2560x1440; with a picture (a frame dump), writes it regraded by the given values to `out.ppm`.
pub fn selftest(out_path: &str, picture: Option<&str>, values: Option<&str>) -> Result<(), String> {
    super::headless(&[]);
    let g = gpu::gpu();
    let make = |w: u32, h: u32| texture(temporal::storage_texture(70, w, h)).ok_or("no texture");
    let upload = |t: &Texture, bytes: &[u8]| {
        let r = super::objects::Region { x: 0, y: 0, z: 0, w: t.width as u64, h: t.height as u64, d: 1 };
        super::encode::upload(g, t, r, 0, 0, bytes.as_ptr(), t.width as u64 * 4, 0);
    };
    // Through `screen`, so the way back into the frame is tested too.
    let run = |t: &Texture, look: Option<Look>| -> Vec<u8> {
        *LOOK.lock().unwrap() = look;
        let b = super::objects::make_buffer(g, t.width as u64 * t.height as u64 * 4, 0x2, true);
        let region = BufferImageCopy {
            image_subresource: ImageSubresourceLayers { aspect_mask: 1, mip_level: 0, base_array_layer: 0, layer_count: 1 },
            image_extent: Extent3D { width: t.width, height: t.height, depth: 1 },
            ..unsafe { std::mem::zeroed() }
        };
        super::encode::immediate(g, |cmd| {
            screen(g, cmd, t);
            super::encode::global_barrier(g, cmd);
            call!(g.f, cmd_copy_image_to_buffer(cmd, t.image, 1, b.buf, 1, &region));
        });
        unsafe { std::slice::from_raw_parts(b.ptr, (t.width * t.height * 4) as usize) }.to_vec()
    };
    let look = |json: &str| -> Option<Look> { parse(&serde_json::from_str(json).ok()?).map(|l| Look { menus: true, ..l }) };

    if let Some(path) = picture {
        let (w, h, pixels) = read_picture(path)?;
        let t = make(w, h)?;
        upload(t, &pixels.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect::<Vec<_>>());
        let got = run(t, look(values.unwrap_or("{}")));
        let rgb: Vec<u8> = got.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        return std::fs::write(out_path, [format!("P6\n{w} {h}\n255\n").into_bytes(), rgb].concat()).map_err(|e| e.to_string());
    }

    // Six wide columns: dark red, green, a pale blue, dark grey, light grey, white; the middle of each is compared.
    const COLOURS: [[u8; 3]; 6] = [[120, 30, 30], [40, 200, 40], [150, 160, 180], [40, 40, 40], [200, 200, 200], [255, 255, 255]];
    const W: u32 = 384;
    const H: u32 = 216;
    let t = make(W, H)?;
    let sample = |json: &str, x: u32, y: u32| -> [i32; 3] {
        upload(t, &(0..W * H).flat_map(|i| { let c = COLOURS[(i % W / 64) as usize]; [c[0], c[1], c[2], 77] }).collect::<Vec<_>>());
        let got = run(t, look(json));
        let p = &got[((y * W + x) * 4) as usize..][..4];
        assert_eq!(p[3], 77, "alpha kept");
        [p[0] as i32, p[1] as i32, p[2] as i32]
    };
    let one = |key: &str, v: i32, column: usize| sample(&format!(r#"{{"values": {{"{key}": {v}}}}}"#), column as u32 * 64 + 32, H / 2);
    let of = |column: usize| COLOURS[column].map(|v| v as i32);
    let spread = |c: [i32; 3]| c.iter().max().unwrap() - c.iter().min().unwrap();
    let sum = |c: [i32; 3]| c.iter().sum::<i32>();
    let mut failed = 0;
    let mut check = |what: &str, ok: bool, got: [i32; 3]| {
        println!("{} {what}: {got:?}", if ok { "ok  " } else { "FAIL" });
        failed += !ok as i32;
    };
    let near = |a: [i32; 3], b: [i32; 3]| a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= 2);
    let c = one("saturation", 0, 0);
    check("neutral leaves the picture alone", c == of(0), c);
    let c = one("sharpen", 1, 2);
    check("the pass itself loses nothing", near(c, of(2)), c);
    let c = one("saturation", -100, 1);
    check("saturation -100 is grey", spread(c) <= 1, c);
    let c = one("saturation", 50, 0);
    check("saturation raises colour", spread(c) > spread(of(0)) + 20, c);
    let (pale, strong) = (one("vibrance", 100, 2), one("vibrance", 100, 1));
    check("vibrance raises pale colours", spread(pale) * 10 > spread(of(2)) * 16, pale);
    check("vibrance spares strong ones", spread(strong) * 10 < spread(of(1)) * 14, strong);
    let (warm, cold) = (one("temperature", 60, 4), one("temperature", -60, 4));
    check("temperature warms", warm[0] > 210 && warm[2] < 190, warm);
    check("temperature cools", cold[0] < 190 && cold[2] > 210, cold);
    let c = one("tint", 80, 4);
    check("tint goes to magenta", c[1] < c[0] && c[1] < c[2], c);
    let c = one("hue", 120, 0);
    check("hue 120 turns red to green", near(c, [30, 120, 30]), c);
    let c = one("sepia", 100, 4);
    check("sepia is brown", c[0] > c[1] && c[1] > c[2] && c[2] > 100, c);
    let c = one("black_white", 100, 0);
    check("black and white is grey", spread(c) <= 1 && c[0] > 30 && c[0] < 70, c);
    let (up, down) = (one("brightness", 50, 4), one("brightness", -50, 4));
    check("brightness up", sum(up) > 660, up);
    check("brightness down", sum(down) < 540, down);
    let (dark, light) = (one("contrast", 80, 3), one("contrast", 80, 4));
    check("contrast darkens darks", dark[0] < 30, dark);
    check("contrast lightens lights", light[0] > 210, light);
    let c = one("gamma", 50, 3);
    check("gamma lifts darks", c[0] > 60, c);
    let c = one("gamma", 50, 5);
    check("gamma keeps white", near(c, of(5)), c);
    let (dark, white) = (one("shadows", 100, 3), one("shadows", 100, 5));
    check("shadows lift darks", dark[0] > 55, dark);
    check("shadows keep white", near(white, of(5)), white);
    let (dark, white) = (one("highlights", -100, 3), one("highlights", -100, 5));
    check("highlights lower lights", white[0] < 210, white);
    check("highlights keep darks", near(dark, of(3)), dark);
    let vignette = r#"{"values": {"vignette": 100}}"#;
    let (middle, corner) = (sample(vignette, W / 2 - 32, H / 2), sample(vignette, W - 1, 0));
    check("vignette keeps the middle", near(middle, of(2)), middle);
    check("vignette darkens corners", corner[0] < 20, corner);
    let grain = r#"{"values": {"grain": 100}}"#;
    let (a, b) = (sample(grain, 220, 100), sample(grain, 221, 100));
    check("grain differs between pixels", a != b, [a[0], b[0], 40]);
    // Near the edge between light grey (left of x = 320) and white.
    let c = sample(r#"{"values": {"fringes": 100}}"#, 318, 5);
    check("fringes split colours at the edges", spread(c) > 10, c);
    let c = sample(r#"{"values": {"sharpen": 100}}"#, 319, H / 2);
    check("sharpen deepens an edge", c[0] < 195, c);
    let c = sample(r#"{"values": {"glow": 100}}"#, 250, H / 2);
    check("glow spreads into the dark", c[0] > 60, c);

    // The game world only: which of the textures Roblox's last pass samples first is regraded.
    let window = temporal::storage_texture(70, W, H);
    texture(window).ok_or("no texture")?.borrowed = true; // as a swapchain image is
    let mut world = |what: &str, format: u64, size: (u32, u32), json: &str, want: Option<(u32, u32)>| {
        *LOOK.lock().unwrap() = parse(&serde_json::from_str(json).unwrap());
        let scene = temporal::drawn_texture(format, size.0, size.1);
        super::upscale::seen(scene, W, H);
        let mut views = None;
        super::encode::immediate(g, |cmd| views = super::upscale::before_pass(g, cmd, window, W, H));
        let ours = texture(TARGETS.lock().unwrap()[0]).unwrap();
        let got = views.filter(|v| v.0 == texture(scene).unwrap().view && v.1 == ours.view).map(|_| (ours.width, ours.height));
        check(what, got == want && (want.is_some() || views.is_none()), [got.map_or(0, |s| s.0 as i32), got.map_or(0, |s| s.1 as i32), views.is_some() as i32]);
    };
    let grey = r#"{"values": {"saturation": -100}}"#;
    world("world only: the scene at native size", 90, (W, H), grey, Some((W, H)));
    world("world only: a full-screen UI layer is left alone", 70, (W, H), grey, None);
    world("world only: a smaller scene, after the upscaler", 90, (W / 2, H / 2), grey, Some((W, H)));
    world("effects off: the native scene is left alone", 90, (W, H), "{}", None);

    let t = make(2560, 1440)?;
    let gpu_ms = |json: &str| {
        *LOOK.lock().unwrap() = look(json);
        let run = |n: u32| {
            let start = std::time::Instant::now();
            for _ in 0..n {
                super::encode::immediate(g, |cmd| screen(g, cmd, t));
            }
            start.elapsed().as_secs_f64() * 1e3 / n as f64
        };
        run(20);
        run(200)
    };
    let empty = gpu_ms("{}");
    let all: String = KEYS.iter().map(|k| format!(r#""{k}": 50"#)).collect::<Vec<_>>().join(",");
    for (what, json) in [("colour only", r#"{"values": {"saturation": 50}}"#.to_owned()), ("everything", format!(r#"{{"values": {{{all}}}}}"#))] {
        println!("2560x1440, {what}: {:.2} ms a frame", gpu_ms(&json) - empty);
    }
    if failed > 0 { Err(format!("{failed} checks failed")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profiles() {
        let look = parse(&serde_json::json!({ "menus": true, "values": { "saturation": 20, "hue": -90, "glow": 900, "other": 5 } })).unwrap();
        assert!(look.menus && look.v[0] == 0.2 && look.v[4] == -0.5);
        assert_eq!((KEYS[16], look.v[16]), ("glow", 1.0), "clamped; `apply` reads the glow from there");
        assert_eq!(parse(&serde_json::json!({ "values": { "saturation": 0 } })), None, "neutral: nothing to do");
        assert_eq!(parse(&serde_json::json!({})), None);
    }
    #[test]
    fn roblox_bloom() {
        let of = |bloom, threshold| bloom_of(&serde_json::json!({ "values": { "bloom": bloom, "bloom_threshold": threshold } }));
        assert_eq!((of(0, 0), of(-100, 100), of(-50, 50), of(-900, 900)), ([1.0, 1.0], [0.0, 4.0], [0.5, 2.5], [0.0, 4.0]));
        assert_eq!(parse(&serde_json::json!({ "values": { "bloom": 50 } })), None, "no regrade pass for it");
        let mut block = [1.0; 72];
        patch_bloom(&mut block, of(-50, 100));
        assert!(block[44] == 0.5 && block[45] == 4.0 && block.iter().filter(|&&v| v != 1.0).count() == 2);
    }
}

//! Translated shaders. `air2spv` turns the client's shaders_metal_osx.pack into SPIR-V once per client version
//! (~6 s), cached in `$XDG_CACHE_HOME/starlight/metal/<version-…>/`: `<fnv1a64>.spv` + `INDEX`
//! (`hash packIndex stage bindings…`). The three compute kernels Roblox compiles from MSL source at run time
//! (Resources/builtins.shaders) are GLSL here, built with the system glslangValidator into the same cache.

use super::objects::{Function, binding_of};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

struct Cache {
    dir: PathBuf,
    index: HashMap<u64, (u8, Vec<String>)>,
    /// Variants for `motion`, `<hash>.<kind>.spv`: 'm' and 'o' of vertex shaders, 'a' of fragment shaders.
    variants: HashMap<(u8, u64), Vec<String>>,
}

/// air2spv's index (its number changes with the output's format).
const INDEX: &str = "index-4.txt";

fn app_contents() -> Option<PathBuf> {
    // The canonical .../version-…/RobloxPlayer.app/Contents/MacOS/RobloxPlayer (Roblox changes directory, so
    // argv's relative path would not do).
    let exe = crate::shims::executable_path().to_str().ok()?.to_owned();
    Some(Path::new(&exe).parent()?.parent()?.to_path_buf())
}

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| {
        let contents = app_contents().unwrap_or_default();
        let version = contents.ancestors().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned())
            .find(|n| n.starts_with("version-")).unwrap_or_else(|| "unknown".into());
        let base = std::env::var("XDG_CACHE_HOME").map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"));
        let dir = std::env::var("STARLIGHT_METAL_SHADERS").map(PathBuf::from)
            .unwrap_or_else(|_| base.join("starlight/metal").join(&version));
        if !dir.join(INDEX).exists() {
            translate(&contents, &dir);
        }
        let (mut index, mut variants) = (HashMap::new(), HashMap::new());
        for line in std::fs::read_to_string(dir.join(INDEX)).unwrap_or_default().lines() {
            let mut w = line.split_whitespace();
            let (Some(h), Some(_n), Some(stage)) = (w.next(), w.next(), w.next()) else { continue };
            if let Ok(h) = u64::from_str_radix(h, 16) {
                let notes = w.map(str::to_owned).collect();
                match stage.as_bytes()[0] {
                    kind @ (b'm' | b'o' | b'a') => _ = variants.insert((kind, h), notes),
                    stage => _ = index.insert(h, (stage, notes)),
                }
            }
        }
        eprintln!("starlight-rt: Metal shaders: {} in {}", index.len(), dir.display());
        Cache { dir, index, variants }
    })
}

fn translate(contents: &Path, dir: &Path) {
    let pack = contents.join("Resources/shaders/shaders_metal_osx.pack");
    let tool = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("air2spv")))
        .filter(|p| p.exists()).unwrap_or_else(|| PathBuf::from("air2spv"));
    let _ = std::fs::create_dir_all(dir);
    eprintln!("starlight-rt: translating Metal shaders ({}) into {} …", pack.display(), dir.display());
    match std::process::Command::new(&tool).arg(&pack).arg(dir).status() {
        Ok(s) if s.success() => {}
        Ok(s) => eprintln!("starlight-rt: air2spv: {s} (some shaders failed)"),
        Err(e) => eprintln!("starlight-rt: cannot run {}: {e} (build it with shaderc/build.sh)", tool.display()),
    }
}

fn read_spv(path: &Path) -> Option<Vec<u32>> {
    let bytes = std::fs::read(path).ok()?;
    Some(bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

pub fn lookup(hash: u64) -> Option<Function> {
    let c = cache();
    let (stage, notes) = c.index.get(&hash)?;
    let spirv = read_spv(&c.dir.join(format!("{hash:016x}.spv")))?;
    let bindings = notes.iter().filter_map(|n| binding_of(n, *stage)).collect();
    Some(Function { spirv: Arc::new(spirv), stage: *stage, bindings, hash })
}

/// A shader's variant for `motion` (see air2spv), if it has one.
pub fn variant(kind: u8, hash: u64) -> Option<Arc<super::motion::Shader>> {
    type Loaded = HashMap<(u8, u64), Option<Arc<super::motion::Shader>>>;
    static LOADED: std::sync::Mutex<Option<Loaded>> = std::sync::Mutex::new(None);
    let c = cache();
    let notes = c.variants.get(&(kind, hash))?;
    LOADED.lock().unwrap().get_or_insert_default().entry((kind, hash)).or_insert_with(|| {
        let spirv = read_spv(&c.dir.join(format!("{hash:016x}.{}.spv", kind as char)))?;
        super::motion::Shader::new(spirv, kind == b'a', notes.iter().map(String::as_str)).map(Arc::new)
    }).clone()
}

/// The first shader whose `kind` variant has bindings that `f` accepts (`motion::selftest`).
pub fn find_variant(kind: u8, f: impl Fn(&[&str], u64) -> bool) -> Option<Function> {
    let c = cache();
    let plain = |h: &u64| !c.index.get(h).is_some_and(|i| i.1.iter().any(|n| n == "r3")); // needs one more buffer
    let hash = c.variants.iter().filter(|((k, h), n)| *k == kind && plain(h) && f(&n.iter().map(String::as_str).collect::<Vec<_>>(), *h)).map(|(k, _)| k.1).min()?;
    lookup(hash)
}

/// Roblox's builtins.shaders kernels (MSL source in the app bundle), as GLSL with the same bindings:
/// buffer(0) BlitParams (uniform), buffer(1) texel bytes (storage), texture(0) destination (storage image).
const BUILTINS: &[(&str, &str)] = &[
    ("blitTexture3D_RGBA8", "image3D dst; void main(){ uvec3 g=gl_GlobalInvocationID; if(all(lessThan(g,p.size))){
        uint w=src[g.x+g.y*p.stride.x+g.z*p.stride.y]; imageStore(dst, ivec3(g+p.offset), unpackUnorm4x8(w)); } }"),
    ("blitTexture2D_R8", "image2D dst; void main(){ uvec3 g=gl_GlobalInvocationID; if(all(lessThan(g,p.size))){
        uint i=g.x+g.y*p.stride.x; uint b=(src[i>>2]>>((i&3u)*8u))&0xffu;
        imageStore(dst, ivec2(g.xy+p.offset.xy), vec4(float(b)/255.0)); } }"),
    ("blitTexture3D_RG8", "image3D dst; void main(){ uvec3 g=gl_GlobalInvocationID; if(all(lessThan(g,p.size))){
        uint i=g.x+g.y*p.stride.x+g.z*p.stride.y; uint h=(src[i>>1]>>((i&1u)*16u))&0xffffu;
        imageStore(dst, ivec3(g+p.offset), vec4(float(h&0xffu)/255.0, float(h>>8)/255.0, 0.0, 0.0)); } }"),
];

/// Starlight's own GLSL (`stage`: vert, frag, comp), compiled once with the system glslangValidator into the cache.
pub fn glsl(name: &str, stage: &str, source: &str) -> Option<Vec<u32>> {
    let c = cache();
    let hash = super::objects::fnv1a(source.as_bytes());
    let out = c.dir.join(format!("starlight-{name}-{hash:016x}.{stage}.spv"));
    if !out.exists() {
        let src = c.dir.join(format!("starlight-{name}-{hash:016x}.{stage}"));
        std::fs::write(&src, source).ok()?;
        let ok = std::process::Command::new("glslangValidator").args(["-V", "--target-env", "vulkan1.3", "-o"]).arg(&out).arg(&src)
            .stdout(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
        if !ok {
            eprintln!("starlight-rt: glslangValidator failed for {}", src.display());
            return None;
        }
    }
    read_spv(&out)
}

pub fn builtin(name: &str) -> Option<Function> {
    let body = BUILTINS.iter().find(|b| b.0 == name)?.1;
    let c = cache();
    let out = c.dir.join(format!("builtin-{name}.spv"));
    if !out.exists() {
        let src = c.dir.join(format!("builtin-{name}.comp"));
        let glsl = format!(
            "#version 450\nlayout(local_size_x=1,local_size_y=1,local_size_z=1) in;\n\
             layout(set=0,binding=0) uniform P {{ uvec3 offset; uvec3 size; uvec2 stride; }} p;\n\
             layout(set=0,binding=1,std430) readonly buffer S {{ uint src[]; }};\n\
             layout(set=0,binding=32) writeonly uniform {body}\n");
        std::fs::write(&src, glsl).ok()?;
        let ok = std::process::Command::new("glslangValidator").args(["-V", "--target-env", "vulkan1.3", "-e", "main0",
            "--source-entrypoint", "main", "-o"]).arg(&out).arg(&src).status().is_ok_and(|s| s.success());
        if !ok {
            eprintln!("starlight-rt: glslangValidator failed for {name}");
            return None;
        }
    }
    let spirv = read_spv(&out)?;
    let bindings = ["u0", "r1", "i0"].iter().filter_map(|n| binding_of(n, b'c')).collect();
    Some(Function { spirv: Arc::new(spirv), stage: b'c', bindings, hash: 0 })
}

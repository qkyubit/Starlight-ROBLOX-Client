//! Customisation (death sound, classic movement sounds, font, skybox, cursors): files layered over Roblox's
//! content through the runtime's file overlay. Before each launch `build` fills `<data>/presets` from the
//! config; the runtime reads the user's mods folder first, then that one. The client stays untouched.
//!
//! Classic sounds and the classic sky come from Roblox's own uploaded copies of its retired files: the client
//! lists them (old `rbxasset://` path -> asset ID) in its legacy-asset table, and assetdelivery.roblox.com
//! serves them. They are downloaded once into the cache; Starlight ships none of them.

use crate::*;
use std::path::Path;

/// Retired movement sounds (2008-2015 character sounds) -> the files today's client plays.
const CLASSIC_SOUNDS: &[(&str, u64)] = &[
    ("content/sounds/action_footsteps_plastic.mp3", 911770185), // bfsl-minifigfoots1.mp3
    ("content/sounds/action_jump.mp3", 911771771),               // button.mp3
    ("content/sounds/action_get_up.mp3", 911784968),             // hit.mp3
    ("content/sounds/action_falling.ogg", 911864050),            // swoosh.mp3
    ("content/sounds/action_jump_land.mp3", 911853182),          // splat.mp3
];
/// Default-sky faces in the client and the classic sky (null_plainsky512_<face>.jpg) for each.
const SKY: &str = "PlatformContent/pc/textures/sky/sky512_";
pub const SKY_FACES: [(&str, u64); 6] =
    [("up", 12221917), ("dn", 12221876), ("lf", 12221895), ("rt", 12221908), ("ft", 12221889), ("bk", 12221870)];
pub const CURSORS: [&str; 3] = ["ArrowCursor", "ArrowFarCursor", "IBeamCursor"];
/// Roblox loads each cursor from either copy (the current set and the legacy one), so both are replaced.
const CURSOR_DIRS: [&str; 2] = ["content/textures/Cursors/KeyboardMouse/", "content/textures/"];
const DEATH: &str = "content/sounds/ouch.ogg"; // what the default death sound (rbxasset://sounds/uuhhh.mp3) plays
const OOF: &str = "content/sounds/oof.ogg"; // the classic oof (the client maps the old uuhhh.wav to it)

/// Slots for the user's own files (stored in `custom_dir()` under the slot's name).
pub fn slots() -> Vec<String> {
    let mut s = vec!["death".to_owned(), "font".to_owned()];
    s.extend(SKY_FACES.iter().map(|(f, _)| format!("sky_{f}")));
    s.extend(CURSORS.iter().map(|c| format!("cursor_{c}")));
    s
}
pub fn custom_dir() -> PathBuf {
    profiles::dir().join("custom")
}
fn presets_dir() -> PathBuf {
    profiles::dir().join("presets")
}

/// The overlay folders for STARLIGHT_MODS: the user's mods first (they win), then the presets.
pub fn overlay() -> String {
    env::join_paths([mods_dir(), presets_dir()]).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Rebuilds the presets folder from the config. Missing downloads or files are reported and skipped.
pub fn build(c: &CustomiseConfig, app: &Path, progress: Progress) -> Result<()> {
    let out = presets_dir();
    let _ = fs::remove_dir_all(&out);
    let res = app.join("Contents/Resources");
    let custom = custom_dir();
    let mut placed = Vec::new();
    let mut put = |rel: &str, from: &Path| {
        let to = out.join(rel);
        let done = fs::create_dir_all(to.parent().unwrap_or(&out)).and_then(|_| fs::hard_link(from, &to).or_else(|_| fs::copy(from, &to).map(|_| ())));
        match done {
            Ok(()) => placed.push(rel.to_owned()),
            Err(e) => eprintln!("customise: {rel}: {e}"),
        }
    };
    let custom_file = |slot: &str| Some(custom.join(slot)).filter(|p| p.is_file());

    match c.death_sound.as_str() {
        "oof" => put(DEATH, &res.join(OOF)),
        "custom" => custom_file("death").into_iter().for_each(|f| put(DEATH, &f)),
        _ => {}
    }
    if c.classic_sounds {
        progress("Preparing classic sounds", "Roblox's copies of its retired movement sounds");
        for (rel, id) in CLASSIC_SOUNDS {
            match asset(*id) {
                Ok(f) => put(rel, &f),
                Err(e) => progress("Preparing classic sounds", &format!("{rel}: {e} (skipped)")),
            }
        }
    }
    if c.font == "custom"
        && let Some(f) = custom_file("font")
    {
        for name in font_targets(&res.join("content/fonts"), &c.font_scope) {
            put(&format!("content/fonts/{name}"), &f);
        }
    }
    for (face, id) in SKY_FACES {
        let rel = format!("{SKY}{face}.tex");
        match c.sky.as_str() {
            "classic" => match asset(id) {
                Ok(f) => put(&rel, &f),
                Err(e) => progress("Preparing the classic sky", &format!("{face}: {e} (skipped)")),
            },
            "custom" => custom_file(&format!("sky_{face}")).into_iter().for_each(|f| put(&rel, &f)),
            _ => {}
        }
    }
    if c.cursors == "custom" {
        for name in CURSORS {
            if let Some(f) = custom_file(&format!("cursor_{name}")) {
                for dir in CURSOR_DIRS {
                    put(&format!("{dir}{name}.png"), &f);
                }
            }
        }
    }
    if !placed.is_empty() {
        progress("Applying customisation", &placed.join(", "));
    }
    Ok(())
}

/// Font files the user's font replaces: Roblox's UI font (BuilderSans) or every font games can pick. Script
/// fallbacks (Noto) and emoji stay, so text in other alphabets and emoji keep rendering.
fn font_targets(fonts: &Path, scope: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fonts)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".ttf") || n.ends_with(".otf"))
        .filter(|n| match scope {
            "all" => !n.starts_with("Noto") && !n.to_ascii_lowercase().contains("emoji"),
            _ => n.starts_with("BuilderSans-"),
        })
        .collect();
    names.sort();
    names
}

/// One of Roblox's assets, downloaded once into the cache.
fn asset(id: u64) -> Result<PathBuf> {
    let dir = cache_dir().join("assets");
    let path = dir.join(id.to_string());
    if path.is_file() {
        return Ok(path);
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{id}"));
    let url = format!("https://assetdelivery.roblox.com/v1/asset/?id={id}");
    run(Command::new("curl").args(["-fsSL", "--compressed", "--max-time", "20", "-o"]).arg(&tmp).arg(&url))?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Saves the user's file for a slot (from the GUI, base64).
pub fn save(slot: &str, data_b64: &str) -> Result<()> {
    if !slots().iter().any(|s| s == slot) {
        return Err(format!("unknown slot {slot}"));
    }
    let bytes = base64_decode(data_b64).ok_or("bad file data")?;
    if bytes.is_empty() {
        return Err("empty file".into());
    }
    fs::create_dir_all(custom_dir()).map_err(|e| e.to_string())?;
    fs::write(custom_dir().join(slot), bytes).map_err(|e| e.to_string())
}
pub fn clear(slot: &str) -> Result<()> {
    if !slots().iter().any(|s| s == slot) {
        return Err(format!("unknown slot {slot}"));
    }
    let _ = fs::remove_file(custom_dir().join(slot));
    Ok(())
}

/// For the GUI: which slots hold a file, the cursors as data URLs (custom and Roblox's), the preset sounds.
pub fn gui_state(app: &Path) -> Value {
    let res = app.join("Contents/Resources");
    let data_url = |mime: &str, p: &Path| fs::read(p).ok().map(|b| format!("data:{mime};base64,{}", base64_encode(&b)));
    let set: serde_json::Map<String, Value> = slots().into_iter().map(|s| { let on = custom_dir().join(&s).is_file(); (s, Value::from(on)) }).collect();
    let cursors: serde_json::Map<String, Value> = CURSORS
        .iter()
        .map(|c| {
            let custom = data_url("image/png", &custom_dir().join(format!("cursor_{c}")));
            let default = data_url("image/png", &res.join(format!("{}{c}.png", CURSOR_DIRS[0])));
            (c.to_string(), serde_json::json!({ "custom": custom, "default": default }))
        })
        .collect();
    serde_json::json!({
        "set": set,
        "cursors": cursors,
        "sounds": { "default": data_url("audio/ogg", &res.join(DEATH)), "oof": data_url("audio/ogg", &res.join(OOF)) },
        "fontsUi": font_targets(&res.join("content/fonts"), "ui").len(),
        "fontsAll": font_targets(&res.join("content/fonts"), "all").len(),
    })
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}
/// Standard base64; a `data:...;base64,` prefix is skipped.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.split_once(";base64,").map_or(text, |(_, d)| d);
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = acc << 6 | B64.iter().position(|&b| b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_round_trip() {
        for s in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\x00\xff\x10binary"] {
            assert_eq!(base64_decode(&base64_encode(s)).as_deref(), Some(s));
        }
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_decode("data:audio/ogg;base64,Zm9vYg==").as_deref(), Some(&b"foob"[..]));
        assert!(base64_decode("not*base64").is_none());
    }
    #[test]
    fn font_scope() {
        let dir = env::temp_dir().join(format!("starlight-fonts-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for n in ["BuilderSans-Bold.otf", "Arimo-Regular.ttf", "NotoSansThaiUI-Regular.ttf", "TwemojiMozilla.ttf", "RobloxEmoji.ttf", "families"] {
            fs::write(dir.join(n), "").unwrap();
        }
        assert_eq!(font_targets(&dir, "ui"), ["BuilderSans-Bold.otf"]);
        assert_eq!(font_targets(&dir, "all"), ["Arimo-Regular.ttf", "BuilderSans-Bold.otf"]);
        let _ = fs::remove_dir_all(&dir);
    }
}

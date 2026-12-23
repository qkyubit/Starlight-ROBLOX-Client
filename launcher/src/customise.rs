//! Customisation (death sound, classic movement sounds, font, skybox, cursors, single files): files layered over Roblox's
//! content through the runtime's file overlay. Before each launch `build` fills `<data>/presets` from the
//! config; the runtime reads the user's mods folder first, then that one. The client stays untouched.
//!
//! Classic sounds and the classic sky come from Roblox's own uploaded copies of its retired files: the client
//! lists them (old `rbxasset://` path -> asset ID) in its legacy-asset table, and assetdelivery.roblox.com
//! serves them. They are downloaded once into the cache; Starlight ships none of them.

use crate::socks::{B64, base64_encode};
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

/// One of Roblox's files that the Mods page offers to replace. The user's file is kept under the slot's name, so it
/// survives Roblox renaming its own.
struct File {
    slot: &'static str,
    group: &'static str,
    label: &'static str,
    hint: &'static str,
    paths: &'static [&'static str],
}
const fn file(group: &'static str, slot: &'static str, label: &'static str, hint: &'static str, paths: &'static [&'static str]) -> File {
    File { slot, group, label, hint, paths }
}
/// Only files that 0.751 really opens: seen in its log of opened files, or named by its scripts (most of `content/` is
/// left over or for Studio). Roblox goes by a file's content, not its name: a PNG under a `.dds` name works.
const FILES: &[File] = &[
    file("Character sounds", "file_footsteps", "Footsteps", "Walking, running and climbing. Repeats while you move.", &["content/sounds/action_footsteps_plastic.mp3"]),
    file("Character sounds", "file_jump", "Jump", "", &["content/sounds/action_jump.mp3"]),
    file("Character sounds", "file_land", "Landing", "", &["content/sounds/action_jump_land.mp3"]),
    file("Character sounds", "file_fall", "Falling", "The wind of a long fall. Repeats.", &["content/sounds/action_falling.ogg"]),
    file("Character sounds", "file_get_up", "Getting up", "", &["content/sounds/action_get_up.mp3"]),
    file("Character sounds", "file_swim", "Swimming", "Repeats while you swim.", &["content/sounds/action_swim.mp3"]),
    file("Character sounds", "file_splash", "Splash", "Falling into water.", &["content/sounds/impact_water.mp3"]),
    file("Pointers", "file_shift_lock", "Shift lock", "In the middle of the screen while the mouse is locked. Over 64 pixels, it is scaled to Roblox's 32.", &["content/textures/MouseLockedCursor.png"]),
    file("Pointers", "file_drag_hover", "Open hand", "Over something you can drag.", &["content/textures/Cursors/DragDetector/HoverCursor.png"]),
    file("Pointers", "file_drag_active", "Closed hand", "While you drag it.", &["content/textures/Cursors/DragDetector/ActivatedCursor.png"]),
    file("World", "file_sun", "Sun", "Roblox's own is drawn on black.", &["content/sky/sun.jpg"]),
    file("World", "file_moon", "Moon", "Roblox's own is drawn on black.", &["content/sky/moon.jpg"]),
    file("World", "file_face", "Default face", "Characters without a face of their own.", &["content/textures/face.png"]),
    file("World", "file_studs", "Studs", "Old-style parts. A tall sheet: keep its layout.", &["PlatformContent/pc/textures/studs.dds"]),
    file("World", "file_fire", "Fire", "Roblox's standard fire effect.", &["content/textures/particles/fire_main.dds"]),
    file("World", "file_smoke", "Smoke", "Roblox's standard smoke effect.", &["content/textures/particles/smoke_main.dds"]),
    file("World", "file_sparkles", "Sparkles", "Also what particles look like when a game sets no picture.", &["content/textures/particles/sparkles_main.dds"]),
    file("World", "file_explosion", "Explosion", "The ball of fire.", &["content/textures/particles/explosion01_core_main.dds"]),
    file("World", "file_force_field", "Force field", "Around characters that just spawned.", &["content/textures/particles/forcefield_vortex_main.dds"]),
    file("Interface", "file_hurt", "Damage flash", "Over the whole screen when you lose health.", &["content/textures/ui/TopBar/HurtOverlayAsset.png"]),
    file("Interface", "file_emotes", "Emote wheel", "The lines and the middle.", &["content/textures/ui/Emotes/Large/SegmentedCircle.png", "content/textures/ui/Emotes/Small/SegmentedCircle.png"]),
    file("Interface", "file_emotes_back", "Emote wheel background", "", &["content/textures/ui/Emotes/Large/CircleBackground.png", "content/textures/ui/Emotes/Small/CircleBackground.png"]),
    file("Interface", "file_logo", "Roblox logo", "On the page where you log in.", &["ExtraContent/textures/ui/LuaApp/graphic/Auth/logo_white_1x.png"]),
];

/// `path` and the copies of it that Roblox takes on high-DPI screens.
fn variants(res: &Path, path: &str) -> Vec<String> {
    let (stem, ext) = path.rsplit_once('.').unwrap_or((path, ""));
    let mut all = vec![path.to_owned()];
    all.extend(["@2x", "@3x"].iter().map(|k| format!("{stem}{k}.{ext}")).filter(|p| res.join(p).is_file()));
    all
}

/// Slots for the user's own files (stored in `custom_dir()` under the slot's name).
pub fn slots() -> Vec<String> {
    let mut s = vec!["death".to_owned(), "font".to_owned(), icons::LAUNCHER.to_owned(), icons::GAME.to_owned()];
    s.extend(FILES.iter().map(|f| f.slot.to_owned()));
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
        // The first one wins. Never copy over it either: it is a link to the user's file or the cache.
        if to.exists() {
            return;
        }
        let done = fs::create_dir_all(to.parent().unwrap_or(&out)).and_then(|_| fs::hard_link(from, &to).or_else(|_| fs::copy(from, &to).map(|_| ())));
        match done {
            Ok(()) => placed.push(rel.to_owned()),
            Err(e) => eprintln!("customise: {rel}: {e}"),
        }
    };
    let custom_file = |slot: &str| Some(custom.join(slot)).filter(|p| p.is_file());

    for f in FILES {
        if let Some(own) = custom_file(f.slot) {
            f.paths.iter().flat_map(|p| variants(&res, p)).for_each(|rel| put(&rel, &own));
        }
    }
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
    if c.system_cursor {
        // The runtime knows this picture by its first pixel. Games' own pointers and the shift lock crosshair stay.
        let stand_in = out.join("desktop-pointer.png");
        match fs::create_dir_all(&out).and_then(|_| fs::write(&stand_in, include_bytes!("desktop-pointer.png"))) {
            Ok(()) => CURSOR_DIRS.iter().flat_map(|d| CURSORS.map(|c| format!("{d}{c}.png"))).for_each(|rel| put(&rel, &stand_in)),
            Err(e) => eprintln!("customise: {}: {e}", stand_in.display()),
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
    run(proxy::curl()?.args(["-fsSL", "--compressed", "--max-time", "20", "-o"]).arg(&tmp).arg(&url))?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn is_sound(slot: &str) -> bool {
    slot == "death" || FILES.iter().any(|f| f.slot == slot && f.paths[0].contains("/sounds/"))
}
/// Can Roblox read this file in that place? It would only log a failure and show or play nothing.
fn check(slot: &str, b: &[u8]) -> Result<()> {
    let starts = |with: &[&[u8]]| with.iter().any(|w| b.starts_with(w));
    let (ok, wanted) = if is_sound(slot) {
        (starts(&[b"OggS", b"ID3", b"RIFF"]) || matches!(b, [0xff, x, ..] if x & 0xe0 == 0xe0), "a sound (.ogg, .mp3 or .wav)")
    } else if slot == "font" {
        (starts(&[b"\0\x01\0\0", b"OTTO", b"true", b"ttcf"]), "a font (.ttf or .otf)")
    } else if slot.starts_with("icon_") {
        (starts(&[b"\x89PNG"]), "a picture (.png)") // the page turns others into one
    } else {
        (starts(&[b"\x89PNG", b"\xff\xd8\xff", b"DDS "]), "a picture (.png, .jpg or .dds)")
    };
    if ok { Ok(()) } else { Err(format!("That file is not {wanted}.")) }
}

/// Saves the user's file for a slot (from the GUI, base64).
pub fn save(slot: &str, data_b64: &str) -> Result<()> {
    if !slots().iter().any(|s| s == slot) {
        return Err(format!("unknown slot {slot}"));
    }
    let bytes = base64_decode(data_b64).ok_or("bad file data")?;
    check(slot, &bytes)?;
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

fn data_url(slot: &str, p: &Path) -> Option<String> {
    let mime = if is_sound(slot) { "audio/ogg" } else { "image/png" }; // the page looks at the content, too
    fs::read(p).ok().map(|b| format!("data:{mime};base64,{}", base64_encode(&b)))
}
/// Roblox's file and the user's for one row of the Mods page's list; asked for one by one, they are about 1 MB together.
pub fn preview(app: &Path, slot: &str) -> Value {
    let original = FILES.iter().find(|f| f.slot == slot).and_then(|f| data_url(slot, &app.join("Contents/Resources").join(f.paths[0])));
    let own = slots().iter().any(|s| s == slot).then(|| data_url(slot, &custom_dir().join(slot))).flatten();
    serde_json::json!({ "slot": slot, "original": original, "own": own })
}

/// For the GUI: which slots hold a file, the cursors as data URLs (custom and Roblox's), the preset sounds.
pub fn gui_state(app: &Path) -> Value {
    let res = app.join("Contents/Resources");
    let set: serde_json::Map<String, Value> = slots().into_iter().map(|s| { let on = custom_dir().join(&s).is_file(); (s, Value::from(on)) }).collect();
    let cursors: serde_json::Map<String, Value> = CURSORS
        .iter()
        .map(|c| {
            let custom = data_url(c, &custom_dir().join(format!("cursor_{c}")));
            let default = data_url(c, &res.join(format!("{}{c}.png", CURSOR_DIRS[0])));
            (c.to_string(), serde_json::json!({ "custom": custom, "default": default }))
        })
        .collect();
    let changed = |slot: &str| Some(fs::metadata(custom_dir().join(slot)).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64);
    let files: Vec<Value> = FILES
        .iter()
        .filter(|f| res.join(f.paths[0]).is_file())
        .map(|f| {
            serde_json::json!({ "slot": f.slot, "group": f.group, "label": f.label, "hint": f.hint, "path": f.paths[0], "sound": is_sound(f.slot), "set": changed(f.slot) })
        })
        .collect();
    serde_json::json!({
        "set": set,
        "files": files,
        "cursors": cursors,
        "sounds": { "default": data_url("death", &res.join(DEATH)), "oof": data_url("death", &res.join(OOF)) },
        "fontsUi": font_targets(&res.join("content/fonts"), "ui").len(),
        "fontsAll": font_targets(&res.join("content/fonts"), "all").len(),
    })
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
    fn single_files() {
        let mut names = slots();
        names.sort();
        assert!(names.windows(2).all(|w| w[0] != w[1]), "each slot once");
        for f in FILES {
            assert!(f.slot.starts_with("file_") && !f.paths.is_empty() && f.paths.iter().all(|p| p.contains("Content/") || p.starts_with("content/")));
        }
        // By content, not by name.
        assert!(check("file_jump", b"\xff\xfb\x90").is_ok() && check("file_jump", b"\x89PNG").is_err());
        assert!(check("file_sun", b"\x89PNG").is_ok() && check("sky_up", b"RIFF....WEBP").is_err());
        assert!(check("font", b"OTTO").is_ok() && check("font", b"").is_err());

        let res = env::temp_dir().join(format!("starlight-files-{}", std::process::id()));
        fs::create_dir_all(&res).unwrap();
        for n in ["a.png", "a@2x.png", "b.png"] {
            fs::write(res.join(n), "").unwrap();
        }
        assert_eq!(variants(&res, "a.png"), ["a.png", "a@2x.png"]);
        assert_eq!(variants(&res, "b.png"), ["b.png"]);
        let _ = fs::remove_dir_all(&res);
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

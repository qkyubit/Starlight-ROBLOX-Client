//! The icons of the launcher and of the game window: Starlight's, Roblox's (read from the installed client, never
//! shipped) or the user's own picture, a PNG in the profile's `custom` folder.
use crate::socks::base64_encode;
use crate::{Config, DESKTOP_FILE, MENU_FILE, applications_dir, cache_dir, current_app, customise, data_dir, gui};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

pub const CHOICES: &[&str] = &["starlight", "roblox", "own"];
/// Slots of the user's own files (`customise::save`).
pub const LAUNCHER: &str = "icon_launcher";
pub const GAME: &str = "icon_game";

/// The chosen picture. None: Starlight's, also when the chosen one is not there.
fn png(choice: &str, slot: &str) -> Option<Vec<u8>> {
    match choice {
        "roblox" => largest_png(&fs::read(current_app().join("Contents/Resources/AppIcon.icns")).ok()?),
        "own" => fs::read(customise::custom_dir().join(slot)).ok(),
        _ => None,
    }
}
/// An .icns file is a list of pictures: four letters, the length with these eight bytes, the data.
fn largest_png(icns: &[u8]) -> Option<Vec<u8>> {
    let mut rest = icns.strip_prefix(b"icns")?.get(4..)?;
    let mut best: &[u8] = &[];
    while let Some(head) = rest.get(..8) {
        let picture = rest.get(8..u32::from_be_bytes(head[4..].try_into().ok()?) as usize)?;
        if picture.starts_with(b"\x89PNG") && picture.len() > best.len() {
            best = picture;
        }
        rest = &rest[8 + picture.len()..];
    }
    (!best.is_empty()).then(|| best.to_vec())
}
/// The same as SVG, the one form that the menu, the tray and our pages all take.
fn svg(choice: &str, slot: &str) -> String {
    png(choice, slot).map_or_else(
        || gui::ICON.to_owned(),
        |b| {
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 256 256\">\
                 <image x=\"0\" y=\"0\" width=\"256\" height=\"256\" xlink:href=\"data:image/png;base64,{}\"/></svg>\n",
                base64_encode(&b)
            )
        },
    )
}
/// For our pages.
pub fn launcher_url(config: &Config) -> String {
    url(&svg(&config.launcher.icon, LAUNCHER))
}
pub fn game_url(config: &Config) -> String {
    url(&svg(&config.window.icon, GAME))
}
fn url(svg: &str) -> String {
    format!("data:image/svg+xml;base64,{}", base64_encode(svg.as_bytes()))
}
/// The game window's icon as a PNG file for the runtime. None: it has Starlight's built in.
pub fn game_file(config: &Config) -> Option<PathBuf> {
    let bytes = png(&config.window.icon, GAME)?;
    if config.window.icon == "own" {
        return Some(customise::custom_dir().join(GAME));
    }
    let path = cache_dir().join("roblox-icon.png");
    fs::create_dir_all(cache_dir()).ok()?;
    fs::write(&path, bytes).ok().map(|()| path)
}

/// Studio's icon, for its windows and the menu.
pub fn studio_file() -> Option<PathBuf> {
    let icns = fs::read(crate::studio::STUDIO.current().join("Contents/Resources/AppIcon.icns")).ok()?;
    let path = data_dir().join("studio-icon.png");
    let png = largest_png(&icns)?;
    (fs::read(&path).ok().as_ref() == Some(&png) || fs::write(&path, png).is_ok()).then_some(path)
}

/// The launcher's and the game's icon as files for the menu, the taskbar and the tray. Each picture has a name of its own,
/// because desktops keep an icon they have loaded under a name.
pub fn install(config: &Config) -> [PathBuf; 2] {
    [svg(&config.launcher.icon, LAUNCHER), svg(&config.window.icon, GAME)].map(|svg| {
        let name = if svg == gui::ICON {
            "starlight.svg".to_owned()
        } else {
            let mut h = DefaultHasher::new();
            svg.hash(&mut h);
            format!("starlight-{:016x}.svg", h.finish())
        };
        for dir in [icons_dir().join(THEMED), icons_dir()] {
            let path = dir.join(&name);
            if fs::read_to_string(&path).ok().as_deref() != Some(&svg) {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::write(&path, &svg);
            }
        }
        icons_dir().join(name)
    })
}
/// Where the tray looks (it wants an icon theme).
const THEMED: &str = "hicolor/scalable/apps";
fn icons_dir() -> PathBuf {
    data_dir().join("icons")
}

/// After a change: the menu entries that `register` made get the new icons, and icons nobody uses any more go.
/// Profiles share the entries: the last change counts.
pub fn refresh(config: &Config) {
    let files = install(config);
    for (entry, icon) in [MENU_FILE, DESKTOP_FILE].iter().zip(&files) {
        let path = applications_dir().join(entry);
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let new = with_icon(&text, icon);
        if new != text {
            let _ = fs::write(&path, new);
        }
    }
    for dir in [icons_dir(), icons_dir().join(THEMED)] {
        for old in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = old.file_name();
            if name.to_string_lossy().starts_with("starlight-") && !files.iter().any(|f| f.file_name() == Some(&name)) {
                let _ = fs::remove_file(old.path());
            }
        }
    }
}
fn with_icon(entry: &str, icon: &Path) -> String {
    entry.lines().map(|l| if l.starts_with("Icon=") { format!("Icon={}\n", icon.display()) } else { format!("{l}\n") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icns_and_entries() {
        let part = |kind: &[u8], data: &[u8]| [kind, &(data.len() as u32 + 8).to_be_bytes(), data].concat();
        let file = |parts: &[Vec<u8>]| [&b"icns\0\0\0\0"[..], &parts.concat()].concat();
        let (small, large) = (b"\x89PNGs".to_vec(), b"\x89PNG larger".to_vec());
        let icns = file(&[part(b"ic11", &small), part(b"ic13", &large), part(b"ic04", b"ARGB, longer than both")]);
        assert_eq!(largest_png(&icns), Some(large));
        assert_eq!(largest_png(&icns[..icns.len() - 3]), None, "cut short");
        assert_eq!(largest_png(&file(&[b"ic11\0\0\0\0".to_vec()])), None, "no length");
        assert_eq!(largest_png(b"not icns"), None);
        assert_eq!(with_icon("[Desktop Entry]\nName=a\nIcon=/old.svg\nX=1\n", Path::new("/new.svg")), "[Desktop Entry]\nName=a\nIcon=/new.svg\nX=1\n");
    }
}

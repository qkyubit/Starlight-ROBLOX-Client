//! Visual effects profiles (FEATURES.md Phase 8): Starlight's presets and the player's own, kept in config.toml. The
//! launcher owns them; the runtime draws the one it is sent (`STARLIGHT_EFFECTS` at start, then the control socket)
//! and reports its hotkey. Percent (hue: degrees), 0 = neutral.

use crate::{Config, Result, edit_config, edit_config_at, load_config, session};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// (key, group, label, description, lowest, highest). The keys are the runtime's (`runtime/src/metal/effects.rs`).
pub const SLIDERS: &[(&str, &str, &str, &str, f64, f64)] = &[
    ("saturation", "Colour", "Saturation", "Strength of all colours.", -100.0, 100.0),
    ("vibrance", "Colour", "Vibrance", "Strengthens pale colours and spares strong ones.", -100.0, 100.0),
    ("temperature", "Colour", "Temperature", "Cool blue to warm orange.", -100.0, 100.0),
    ("tint", "Colour", "Tint", "Green to magenta.", -100.0, 100.0),
    ("hue", "Colour", "Hue shift", "Turns every colour around the colour wheel.", -180.0, 180.0),
    ("sepia", "Colour", "Sepia", "The brown of old photographs.", 0.0, 100.0),
    ("black_white", "Colour", "Black and white", "", 0.0, 100.0),
    ("brightness", "Light", "Brightness", "", -100.0, 100.0),
    ("contrast", "Light", "Contrast", "", -100.0, 100.0),
    ("gamma", "Light", "Gamma", "Lightens or darkens the middle tones; black and white stay.", -100.0, 100.0),
    ("shadows", "Light", "Shadows", "Lifts or deepens dark areas.", -100.0, 100.0),
    ("highlights", "Light", "Highlights", "Raises or lowers bright areas.", -100.0, 100.0),
    ("bloom", "Light", "Bloom", "Strength of the glow that games themselves put around bright things. Does nothing in games without it.", -100.0, 100.0),
    ("bloom_threshold", "Light", "Bloom threshold", "How bright something must be to glow so. Lower: more of the world glows.", -100.0, 100.0),
    ("vignette", "Film", "Vignette", "Darkens the corners.", 0.0, 100.0),
    ("grain", "Film", "Film grain", "", 0.0, 100.0),
    ("fringes", "Film", "Colour fringes", "Colours split towards the edges, as in a cheap lens.", 0.0, 100.0),
    ("sharpen", "Detail", "Sharpen", "On top of the upscaler's own sharpening.", 0.0, 100.0),
    ("glow", "Detail", "Glow", "A soft glow of Starlight's own around bright spots, in every game.", 0.0, 100.0),
];

const PRESETS: &[(&str, &[(&str, f64)])] = &[
    ("Vivid", &[("saturation", 12.0), ("vibrance", 40.0), ("contrast", 20.0)]),
    ("Cinematic", &[("saturation", -12.0), ("temperature", 12.0), ("contrast", 30.0), ("highlights", -15.0), ("vignette", 35.0), ("grain", 12.0)]),
    ("Golden hour", &[("temperature", 45.0), ("tint", 8.0), ("vibrance", 20.0), ("highlights", 10.0), ("glow", 20.0)]),
    ("Cold", &[("temperature", -45.0), ("saturation", -15.0), ("contrast", 15.0)]),
    ("Dreamy", &[("glow", 40.0), ("saturation", 10.0), ("contrast", -12.0), ("shadows", 20.0)]),
    ("Crisp", &[("sharpen", 45.0), ("vibrance", 15.0), ("contrast", 12.0)]),
    ("Old photo", &[("sepia", 85.0), ("contrast", -10.0), ("brightness", -8.0), ("vignette", 45.0), ("grain", 30.0)]),
    ("Noir", &[("black_white", 100.0), ("contrast", 65.0), ("shadows", -20.0), ("vignette", 45.0), ("grain", 22.0)]),
];

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(try_from = "BTreeMap<String, Value>")]
pub struct Profile {
    /// Roblox's menus and buttons change too; false = the game world only.
    pub menus: bool,
    pub values: BTreeMap<String, f64>,
}
impl TryFrom<BTreeMap<String, Value>> for Profile {
    type Error = String;
    fn try_from(map: BTreeMap<String, Value>) -> Result<Self> {
        let mut p = Profile::default();
        for (key, v) in map {
            if key == "menus" {
                p.menus = v.as_bool().ok_or("menus: true or false")?;
                continue;
            }
            let &(_, _, _, _, low, high) = SLIDERS.iter().find(|s| s.0 == key).ok_or(format!("unknown effect {key}"))?;
            let n = v.as_f64().filter(|n| (low..=high).contains(n)).ok_or(format!("{key}: a number from {low} to {high}"))?;
            if n != 0.0 {
                p.values.insert(key, n);
            }
        }
        Ok(p)
    }
}
impl Profile {
    fn message(&self) -> Value {
        json!({ "menus": self.menus, "values": self.values })
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct EffectsConfig {
    pub profile: String,
    pub hotkey: String,
    pub profiles: BTreeMap<String, Profile>,
}
impl Default for EffectsConfig {
    fn default() -> Self {
        EffectsConfig { profile: String::new(), hotkey: "F6".into(), profiles: BTreeMap::new() }
    }
}
impl EffectsConfig {
    /// The presets, without those a profile of the player's replaces by name.
    fn presets(&self) -> impl Iterator<Item = (&'static str, Profile)> {
        PRESETS.iter().filter(|p| !self.profiles.contains_key(p.0))
            .map(|(name, values)| (*name, Profile { menus: false, values: values.iter().map(|(k, v)| (k.to_string(), *v)).collect() }))
    }
    /// The profile in use as the runtime reads it; no values when effects are off.
    pub fn message(&self) -> Value {
        let preset = || self.presets().find(|p| p.0 == self.profile).map(|p| p.1);
        self.profiles.get(&self.profile).cloned().or_else(preset).unwrap_or_default().message()
    }
    /// What the hotkey turns on after the profile in use: off, the player's own, then the presets.
    fn next(&self) -> String {
        let names: Vec<&str> = [""].into_iter().chain(self.profiles.keys().map(String::as_str)).chain(self.presets().map(|p| p.0)).collect();
        let at = names.iter().position(|n| *n == self.profile).unwrap_or(0);
        names[(at + 1) % names.len()].to_owned()
    }
}

/// What the Effects page shows.
pub fn gui_state(config: &Config) -> Value {
    let e = &config.effects;
    let list = |name: &str, p: &Profile| { let mut m = p.message(); m["name"] = json!(name); m };
    json!({
        "profile": e.profile,
        "own": e.profiles.iter().map(|(n, p)| list(n, p)).collect::<Vec<_>>(),
        "presets": e.presets().map(|(n, p)| list(n, &p)).collect::<Vec<_>>(),
        "sliders": SLIDERS,
    })
}

/// The saved profile the running game has been sent.
static SENT: Mutex<Option<Value>> = Mutex::new(None);
/// A new game starts: whatever is saved goes to it once it listens.
pub fn new_game() {
    *SENT.lock().unwrap() = None;
}
/// Sends the saved profile to the running game, unless it has it already.
pub fn push(message: &Value) {
    let mut sent = SENT.lock().unwrap();
    if sent.as_ref() != Some(message) && send(message) {
        *sent = Some(message.clone());
    }
}
fn send(message: &Value) -> bool {
    session::ACTIVE.lock().unwrap().as_ref().is_some_and(|c| c.send(&json!({ "effects": message })))
}

fn choose(name: &str) -> Result<Config> {
    let c = edit_config("effects.profile", Some(toml_edit::value(name)))?;
    push(&c.effects.message());
    Ok(c)
}

/// The hotkey was pressed in the game: the next profile, or off.
pub fn next() -> Result<()> {
    let name = load_config()?.effects.next();
    choose(&name)?;
    if let Some(c) = session::ACTIVE.lock().unwrap().as_ref() {
        c.toast(&if name.is_empty() { "Effects off".into() } else { format!("Effects: {name}") }, 2.0);
    }
    Ok(())
}

/// The Effects page: `live` (a slider moves: shown in the running game, not saved: None), `use`, `save`, `rename`, `delete`.
pub fn command(v: &Value) -> Result<Option<Config>> {
    let name = v["name"].as_str().unwrap_or_default().trim();
    let profile = || serde_json::from_value::<Profile>(v["effects"].clone()).map_err(|e| e.to_string());
    let write = |name: &str, p: Option<&Profile>| {
        let table = p.map(|p| {
            let mut t = toml_edit::Table::new();
            t["menus"] = toml_edit::value(p.menus);
            p.values.iter().for_each(|(k, v)| t[k] = toml_edit::value(*v));
            toml_edit::Item::Table(t)
        });
        edit_config_at(&["effects", "profiles", name], table)
    };
    if matches!(v["op"].as_str(), Some("save" | "rename")) && !(1..=40).contains(&name.chars().count()) {
        return Err("A profile's name has 1 to 40 characters.".into());
    }
    match v["op"].as_str() {
        Some("live") => {
            session::tell_games(&json!({ "profile": crate::profiles::active(), "effects": profile()?.message() }));
            return Ok(None);
        }
        Some("use") => {}
        Some("save") => drop(write(name, Some(&profile()?))?),
        Some("rename") => {
            let from = v["from"].as_str().unwrap_or_default();
            let own = load_config()?.effects.profiles;
            let p = own.get(from).ok_or(format!("no profile {from}"))?;
            if from != name && own.contains_key(name) {
                return Err(format!("There is already a profile named {name}."));
            }
            write(from, None)?;
            write(name, Some(p))?;
        }
        Some("delete") => {
            write(name, None)?;
            return choose("").map(Some);
        }
        _ => return Err("effects: unknown command".into()),
    }
    choose(name).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presets_and_cycle() {
        let runtime = include_str!("../../runtime/src/metal/effects.rs");
        for s in SLIDERS {
            assert!(runtime.contains(&format!("\"{}\",", s.0)), "{} is unknown to the runtime", s.0);
        }
        for (name, values) in PRESETS {
            let map = values.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<BTreeMap<_, _>>();
            assert!(Profile::try_from(map).is_ok_and(|p| p.values.len() == values.len()), "{name}");
        }
        let mut e: EffectsConfig = toml::from_str("[profiles.\"My look 2.0\"]\nmenus = true\nsaturation = 20\nhue = 0\n").unwrap();
        assert_eq!(e.message(), json!({ "menus": false, "values": {} }), "off");
        let mut seen = Vec::new();
        for _ in 0..PRESETS.len() + 2 {
            e.profile = e.next();
            seen.push(e.profile.clone());
        }
        assert!(seen[0] == "My look 2.0" && seen[1] == "Vivid" && seen.last().unwrap().is_empty(), "{seen:?}");
        e.profile = "My look 2.0".into();
        assert_eq!(e.message(), json!({ "menus": true, "values": { "saturation": 20.0 } }));
        assert!(toml::from_str::<EffectsConfig>("[profiles.a]\nsaturaton = 20\n").is_err(), "typos are reported");
        assert!(toml::from_str::<EffectsConfig>("[profiles.a]\nsepia = -20\n").is_err(), "out of range");
    }
}

//! starlight: installs, configures and launches the macOS Roblox player under starlight-rt.
//! Network and archive work shells out to curl, unzip, base64 and ping.

mod catalog;
mod client_settings;
mod customise;
mod discord;
mod dlss;
mod effects;
mod gui;
mod servers;
mod session;
mod update;
mod xess;

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::{env, fs};

type Result<T> = std::result::Result<T, String>;

const VERSION_URL: &str = "https://clientsettingscdn.roblox.com/v2/client-version/MacPlayer";
const CDN: &str = "https://setup.rbxcdn.com/mac";
const SETTINGS_URL: &str = "https://clientsettingscdn.roblox.com/v2/settings/application/PCDesktopClient";
const APP: &str = "RobloxPlayer.app";
const FLAGS_IN_APP: &str = "Contents/MacOS/ClientSettings/ClientAppSettings.json";
const BINARY_IN_APP: &str = "Contents/MacOS/RobloxPlayer";
const TELEMETRY_HOSTS: &[&str] = &[
    "client-telemetry.roblox.com",
    "ephemeralcounters.api.roblox.com",
    "metrics.roblox.com",
    "tracing.roblox.com",
    "ncs.roblox.com",
    "gold.roblox.com",
    "abtesting.roblox.com",
    "upload.crashes.roblox.com",
    "upload.crashes.rbxinfra.com",
];

const DEFAULT_CONFIG: &str = r#"# Starlight configuration. Delete a line to get its default back.

# Refuse DNS lookups of Roblox telemetry hosts inside the runtime.
block_telemetry = true
# More hosts for the runtime to refuse.
block_hosts = []

# 0 = no vsync (lowest latency), 1 = vsync, -1 = adaptive vsync.
swap_interval = 0

# Probe the path MTU before launch (cached; re-probe with `starlight mtu`) and hand it
# to the runtime, which caps the client's UDP datagrams to it so RakNet's own MTU
# discovery settles at once instead of losing packets to fragmentation.
# (Roblox's FastFlag allowlist has no MTU flag.)
auto_mtu = false
# Ping target for the probe. The bottleneck is almost always your own link or VPN.
mtu_target = "1.1.1.1"

# Roblox's renderer: "metal" (Metal on Vulkan, full effects) or "gl" (OpenGL, reduced tier). One run: --gl
renderer = "metal"
# Ask Feral GameMode (if installed) to optimise the system while Roblox runs.
gamemode = true
# Soft memory cap in GiB (0 = off): Roblox is told the machine has this much RAM and sizes its caches to it.
memory_cap_gb = 0

# FastFlags for ClientAppSettings.json. Only flags on Roblox's allowlist are written (Roblox
# ignores the rest); `starlight flags` reports any that are skipped. One run: `ff=Name=Value,...`.
[fflags]
# DFIntTextureQualityOverride = 3

# Sound devices (names as `starlight-rt --audio-devices` lists them; "" = system default) and base volumes
# (1.0 = unchanged). microphone = false gives Roblox no microphone at all.
[audio]
output = ""
output_volume = 1.0
input = ""
input_volume = 1.0
microphone = true

# Roblox client settings Starlight writes before every launch (name = value as in GlobalBasicSettings_13.xml),
# so they win over changes made in the game. Set from the Settings page ("pin").
[client_pins]

# Customisation, layered over Roblox's files at run time (the client is never changed). Your own files for
# "custom" are set on the Mods page. Your mods folder wins over all of these.
[customise]
# "default", "oof" (the classic death sound) or "custom".
death_sound = "default"
# The 2008-2015 movement sounds (Roblox's own copies, downloaded once).
classic_sounds = false
# "default" or "custom"; font_scope: "ui" (Roblox's own UI font) or "all" (every font games can pick).
font = "default"
font_scope = "ui"
# The default sky (games with their own sky keep it): "default", "classic" or "custom".
sky = "default"
# "default" or "custom" (your edited cursor images); system_cursor shows the desktop's pointer instead.
cursors = "default"
system_cursor = false

# Upscaling (Metal renderer only).
[upscaling]
# Size of the 3D scene: "native", "quality" (67 %), "balanced" (58 %) or "performance" (50 %). Below native the
# scene is rendered smaller and upscaled to the screen (faster in GPU-heavy games); Roblox's UI stays native.
render_scale = "native"
# How a smaller scene is upscaled: "fsr1" (AMD FSR 1, any GPU, cheapest), "fsr3" (AMD FSR 3.1, any GPU, sharper and
# steadier), "dlss" (NVIDIA RTX; needs NVIDIA's files: `starlight dlss`), "xess" (Intel XeSS, any recent GPU; needs
# Intel's file: `starlight xess`) or "bilinear" (Roblox's own stretch). FSR 3.1, DLSS and XeSS also turn Roblox's
# MSAA off, unless [fflags] sets FIntDebugForceMSAASamples.
upscaler = "fsr1"
# FSR 1 sharpening in stops: 0 = sharpest, 2 = mild.
fsr_sharpness = 0.25
# DLSS model: "K" (best quality), "M", "L", "J", or "default" (NVIDIA picks per mode).
dlss_preset = "K"
# Sharpening after FSR 3.1, DLSS or XeSS in stops: 0 = sharpest, 2 = mild.
dlss_sharpness = 0.0
# Frame generation: shows a made-up picture between every two frames. "off", "dlss" (GeForce RTX 40 or newer, NVIDIA's
# files as for DLSS) or "fsr3" (any GPU). Looks smoother, but controls react a little later. Needs FSR 3.1, DLSS or XeSS
# upscaling.
frame_generation = "off"

# Visual effects (Metal renderer only), made on the launcher's Effects page.
[effects]
# The profile in use: "" (off), one of yours, or a preset: "Vivid", "Cinematic", "Golden hour", "Cold", "Dreamy",
# "Crisp", "Old photo" or "Noir".
profile = ""
# In a game: the next profile, or off.
hotkey = "F6"
# Your own, as [effects.profiles."My look"]: menus = true changes Roblox's menus and buttons too, not only the game
# world. The rest is in percent, 0 or left out = unchanged. -100 to 100: saturation, vibrance, temperature, tint,
# brightness, contrast, gamma, shadows, highlights; 0 to 100: sepia, black_white, vignette, grain, fringes, sharpen,
# glow; hue in degrees, -180 to 180.

# The in-game overlay (Metal renderer): a stats panel and toasts, in the launcher's theme colours.
[overlay]
# Shows or hides the whole overlay in a game (SDL key names: "F7", "Insert", "Ctrl+Shift+O", ...).
hotkey = "F7"
# Stats panel corner: "top-left", "top-right", "bottom-left" or "bottom-right".
position = "top-left"
# What the panel shows (all false: no panel).
fps = true
frame_time = false
server = true
memory = false

# Where game servers are: a toast with the server's location when you join, and a rejoin offer when it is outside
# your country. Each server's IP goes to the geo-IP service.
[region]
toast = true
# Your country as a two-letter code ("DE", "US"); empty: no rejoin offers.
country = ""
# Takes the rejoin offer: Starlight quits and rejoins the game once through Roblox's matchmaking.
rejoin_key = "F8"
geoip_url = "https://ipinfo.io/{ip}/json"

# Discord Rich Presence: the game you play on your Discord profile (needs Discord running).
[discord]
enabled = true
# Discord application whose name shows on your profile: Starlight's own. Your own app's ID (discord.com/developers)
# replaces it; empty: presence off.
application_id = "1583458379677040775"
# Profile buttons: "game" (View game), "game_and_server" (also Join server, which shares your server), "none".
buttons = "game"

# The launcher window and loading popup. Custom CSS: custom.css beside this file.
[launcher]
# Animations, star field, blur and glow; false makes the launcher lighter.
eye_candy = true
# Loading popup while Roblox starts: "low", "detailed" or "verbose".
loading_detail = "detailed"

# Extra environment for the runtime; overrides Starlight's defaults (see `starlight env`).
[env]
# STARLIGHT_METAL = "0"   # Roblox's OpenGL renderer instead of Metal (one run: --gl)
"#;

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Config {
    block_telemetry: bool,
    block_hosts: Vec<String>,
    swap_interval: i32,
    auto_mtu: bool,
    mtu_target: String,
    renderer: String,
    gamemode: bool,
    memory_cap_gb: f64,
    fflags: BTreeMap<String, Value>,
    audio: AudioConfig,
    client_pins: BTreeMap<String, String>,
    customise: CustomiseConfig,
    upscaling: UpscalingConfig,
    effects: effects::EffectsConfig,
    overlay: OverlayConfig,
    region: RegionConfig,
    discord: DiscordConfig,
    launcher: LauncherConfig,
    env: BTreeMap<String, String>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct OverlayConfig {
    hotkey: String,
    position: String,
    fps: bool,
    frame_time: bool,
    server: bool,
    memory: bool,
}
impl Default for OverlayConfig {
    fn default() -> Self {
        OverlayConfig { hotkey: "F7".into(), position: "top-left".into(), fps: true, frame_time: false, server: true, memory: false }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct RegionConfig {
    toast: bool,
    country: String,
    rejoin_key: String,
    geoip_url: String,
}
impl Default for RegionConfig {
    fn default() -> Self {
        RegionConfig { toast: true, country: String::new(), rejoin_key: "F8".into(), geoip_url: "https://ipinfo.io/{ip}/json".into() }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct DiscordConfig {
    enabled: bool,
    application_id: String,
    buttons: String,
}
/// Starlight's own Discord application (made by the project's author); a public ID, not a secret.
const STARLIGHT_DISCORD_APP: &str = "1583458379677040775";
impl Default for DiscordConfig {
    fn default() -> Self {
        DiscordConfig { enabled: true, application_id: STARLIGHT_DISCORD_APP.into(), buttons: "game".into() }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct UpscalingConfig {
    render_scale: String,
    upscaler: String,
    fsr_sharpness: f64,
    dlss_preset: String,
    dlss_sharpness: f64,
    #[serde(deserialize_with = "frame_generation")]
    frame_generation: String,
}
/// Up to 0.2.0 this was a switch, for DLSS.
fn frame_generation<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(match toml::Value::deserialize(d)? {
        toml::Value::Boolean(on) => if on { "dlss" } else { "off" }.into(),
        toml::Value::String(s) => s,
        v => return Err(serde::de::Error::custom(format!("frame_generation: bad value {v}"))),
    })
}
impl Default for UpscalingConfig {
    fn default() -> Self {
        UpscalingConfig { render_scale: "native".into(), upscaler: "fsr1".into(), fsr_sharpness: 0.25, dlss_preset: "K".into(), dlss_sharpness: 0.0, frame_generation: "off".into() }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct CustomiseConfig {
    death_sound: String,
    classic_sounds: bool,
    font: String,
    font_scope: String,
    sky: String,
    cursors: String,
    system_cursor: bool,
}
impl Default for CustomiseConfig {
    fn default() -> Self {
        let d = |s: &str| s.to_owned();
        CustomiseConfig { death_sound: d("default"), classic_sounds: false, font: d("default"), font_scope: d("ui"), sky: d("default"), cursors: d("default"), system_cursor: false }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct AudioConfig {
    output: String,
    output_volume: f64,
    input: String,
    input_volume: f64,
    microphone: bool,
}
impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig { output: String::new(), output_volume: 1.0, input: String::new(), input_volume: 1.0, microphone: true }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct LauncherConfig {
    eye_candy: bool,
    loading_detail: String,
}
impl Default for LauncherConfig {
    fn default() -> Self {
        LauncherConfig { eye_candy: true, loading_detail: "detailed".into() }
    }
}

// Must match DEFAULT_CONFIG (checked by the test).
impl Default for Config {
    fn default() -> Self {
        Config {
            block_telemetry: true,
            block_hosts: Vec::new(),
            swap_interval: 0,
            auto_mtu: false,
            mtu_target: "1.1.1.1".into(),
            renderer: "metal".into(),
            gamemode: true,
            memory_cap_gb: 0.0,
            fflags: BTreeMap::new(),
            audio: AudioConfig::default(),
            client_pins: BTreeMap::new(),
            customise: CustomiseConfig::default(),
            upscaling: UpscalingConfig::default(),
            effects: effects::EffectsConfig::default(),
            overlay: OverlayConfig::default(),
            region: RegionConfig::default(),
            discord: DiscordConfig::default(),
            launcher: LauncherConfig::default(),
            env: BTreeMap::new(),
        }
    }
}

/// What a GUI-editable setting accepts.
enum Kind {
    Bool,
    Choice(&'static [&'static str]),
    Number(f64, f64),
    Text,
}
/// Settings the GUI may change.
const SETTINGS: &[(&str, Kind)] = &[
    ("block_telemetry", Kind::Bool),
    ("auto_mtu", Kind::Bool),
    ("renderer", Kind::Choice(&["metal", "gl"])),
    ("gamemode", Kind::Bool),
    ("memory_cap_gb", Kind::Number(0.0, 1024.0)),
    ("audio.output", Kind::Text),
    ("audio.output_volume", Kind::Number(0.0, 2.0)),
    ("audio.input", Kind::Text),
    ("audio.input_volume", Kind::Number(0.0, 2.0)),
    ("audio.microphone", Kind::Bool),
    ("upscaling.render_scale", Kind::Choice(&["native", "quality", "balanced", "performance"])),
    ("upscaling.upscaler", Kind::Choice(&["fsr1", "fsr3", "dlss", "xess", "bilinear"])),
    ("upscaling.fsr_sharpness", Kind::Number(0.0, 2.0)),
    ("upscaling.dlss_preset", Kind::Choice(&["K", "M", "L", "J", "default"])),
    ("upscaling.dlss_sharpness", Kind::Number(0.0, 2.0)),
    ("upscaling.frame_generation", Kind::Choice(&["off", "dlss", "fsr3"])),
    ("effects.hotkey", Kind::Text),
    ("overlay.hotkey", Kind::Text),
    ("overlay.position", Kind::Choice(&["top-left", "top-right", "bottom-left", "bottom-right"])),
    ("overlay.fps", Kind::Bool),
    ("overlay.frame_time", Kind::Bool),
    ("overlay.server", Kind::Bool),
    ("overlay.memory", Kind::Bool),
    ("region.toast", Kind::Bool),
    ("region.country", Kind::Text),
    ("region.rejoin_key", Kind::Text),
    ("discord.enabled", Kind::Bool),
    ("discord.application_id", Kind::Text),
    ("discord.buttons", Kind::Choice(&["game", "game_and_server", "none"])),
    ("launcher.eye_candy", Kind::Bool),
    ("launcher.loading_detail", Kind::Choice(&["low", "detailed", "verbose"])),
    ("customise.death_sound", Kind::Choice(&["default", "oof", "custom"])),
    ("customise.classic_sounds", Kind::Bool),
    ("customise.font", Kind::Choice(&["default", "custom"])),
    ("customise.font_scope", Kind::Choice(&["ui", "all"])),
    ("customise.sky", Kind::Choice(&["default", "classic", "custom"])),
    ("customise.cursors", Kind::Choice(&["default", "custom"])),
    ("customise.system_cursor", Kind::Bool),
];

fn settings_json(config: &Config) -> serde_json::Map<String, Value> {
    let (a, l, c, u) = (&config.audio, &config.launcher, &config.customise, &config.upscaling);
    let (o, r, d) = (&config.overlay, &config.region, &config.discord);
    [
        ("block_telemetry", Value::from(config.block_telemetry)),
        ("auto_mtu", Value::from(config.auto_mtu)),
        ("renderer", Value::from(config.renderer.as_str())),
        ("gamemode", Value::from(config.gamemode)),
        ("memory_cap_gb", Value::from(config.memory_cap_gb)),
        ("audio.output", Value::from(a.output.as_str())),
        ("audio.output_volume", Value::from(a.output_volume)),
        ("audio.input", Value::from(a.input.as_str())),
        ("audio.input_volume", Value::from(a.input_volume)),
        ("audio.microphone", Value::from(a.microphone)),
        ("upscaling.render_scale", Value::from(u.render_scale.as_str())),
        ("upscaling.upscaler", Value::from(u.upscaler.as_str())),
        ("upscaling.fsr_sharpness", Value::from(u.fsr_sharpness)),
        ("upscaling.dlss_preset", Value::from(u.dlss_preset.as_str())),
        ("upscaling.dlss_sharpness", Value::from(u.dlss_sharpness)),
        ("upscaling.frame_generation", Value::from(u.frame_generation.clone())),
        ("effects.hotkey", Value::from(config.effects.hotkey.as_str())),
        ("overlay.hotkey", Value::from(o.hotkey.as_str())),
        ("overlay.position", Value::from(o.position.as_str())),
        ("overlay.fps", Value::from(o.fps)),
        ("overlay.frame_time", Value::from(o.frame_time)),
        ("overlay.server", Value::from(o.server)),
        ("overlay.memory", Value::from(o.memory)),
        ("region.toast", Value::from(r.toast)),
        ("region.country", Value::from(r.country.as_str())),
        ("region.rejoin_key", Value::from(r.rejoin_key.as_str())),
        ("discord.enabled", Value::from(d.enabled)),
        ("discord.application_id", Value::from(d.application_id.as_str())),
        ("discord.buttons", Value::from(d.buttons.as_str())),
        ("launcher.eye_candy", Value::from(l.eye_candy)),
        ("launcher.loading_detail", Value::from(l.loading_detail.as_str())),
        ("customise.death_sound", Value::from(c.death_sound.as_str())),
        ("customise.classic_sounds", Value::from(c.classic_sounds)),
        ("customise.font", Value::from(c.font.as_str())),
        ("customise.font_scope", Value::from(c.font_scope.as_str())),
        ("customise.sky", Value::from(c.sky.as_str())),
        ("customise.cursors", Value::from(c.cursors.as_str())),
        ("customise.system_cursor", Value::from(c.system_cursor)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

/// Changes one setting in config.toml, keeping the file's comments and layout.
fn set_setting(key: &str, value: &Value) -> Result<Config> {
    let (_, kind) = SETTINGS.iter().find(|(k, _)| *k == key).ok_or(format!("unknown setting {key}"))?;
    let item = match (kind, value) {
        (Kind::Bool, Value::Bool(b)) => toml_edit::value(*b),
        (Kind::Choice(allowed), Value::String(s)) if allowed.contains(&s.as_str()) => toml_edit::value(s.as_str()),
        (Kind::Number(lo, hi), Value::Number(n)) if n.as_f64().is_some_and(|f| (*lo..=*hi).contains(&f)) => toml_edit::value(n.as_f64().unwrap_or(0.0)),
        (Kind::Text, Value::String(s)) => toml_edit::value(s.as_str()),
        _ => return Err(format!("{key}: bad value {value}")),
    };
    edit_config(key, Some(item))
}

/// Sets (or with None removes) one dotted key in config.toml, keeping comments and layout; returns the new config.
fn edit_config(key: &str, item: Option<toml_edit::Item>) -> Result<Config> {
    edit_config_at(&key.split('.').collect::<Vec<_>>(), item)
}
/// The same with the key's parts given one by one (a profile's name may hold dots).
fn edit_config_at(parts: &[&str], item: Option<toml_edit::Item>) -> Result<Config> {
    load_config()?; // writes the default file first if there is none
    let path = config_path();
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut table = doc.as_table_mut();
    for part in &parts[..parts.len() - 1] {
        table = table.entry(part).or_insert(toml_edit::table()).as_table_mut().ok_or(format!("{part} is not a table"))?;
    }
    let last = parts[parts.len() - 1];
    match item {
        Some(item) => table[last] = item,
        None => {
            table.remove(last);
        }
    }
    fs::write(&path, doc.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
    load_config()
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(fallback))
        .join("starlight")
}
fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}
fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache")
}
fn config_path() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("config.toml")
}
/// Mods: files here mirror the client's `Contents/Resources/` (e.g. `content/sounds/ouch.ogg`); the runtime
/// hands Roblox these instead of its own. The client stays untouched.
fn mods_dir() -> PathBuf {
    data_dir().join("mods")
}
fn current_app() -> PathBuf {
    data_dir().join("roblox/current").join(APP)
}

fn load_config() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&path, DEFAULT_CONFIG).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("wrote default config to {}", path.display());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if !out.status.success() {
        return Err(format!("{:?} failed: {}", cmd.get_program(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

fn fetch(url: &str) -> Result<String> {
    run(Command::new("curl").args(["-fsSL", "--max-time", "20", url]))
}

/// Latest MacPlayer version. Falls back to the CDN's own file when roblox.com is unreachable.
fn latest_version() -> Result<String> {
    // Only clientsettingscdn is current: setup.rbxcdn.com/mac/version still names a 2023 build (0.588).
    let json = fetch(VERSION_URL).map_err(|e| format!("cannot reach {VERSION_URL} ({e}); check DNS (`resolvectl query clientsettingscdn.roblox.com`)"))?;
    let version = serde_json::from_str::<Value>(&json)
        .ok()
        .and_then(|v| v["clientVersionUpload"].as_str().map(str::to_owned))
        .ok_or_else(|| format!("no clientVersionUpload in {VERSION_URL}"))?;
    let version = version.trim().to_owned();
    // The version names a directory: accept only what Roblox actually publishes.
    match version.strip_prefix("version-") {
        Some(hex) if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(version),
        _ => Err(format!("unexpected client version {version:?}")),
    }
}

fn install(config: &Config) -> Result<()> {
    let version = latest_version()?;
    let roblox = data_dir().join("roblox");
    let target = roblox.join(&version);
    if target.join(APP).join(BINARY_IN_APP).is_file() {
        println!("Roblox {version} is installed");
    } else {
        let zip = cache_dir().join(format!("{version}-RobloxPlayer.zip"));
        fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
        println!("downloading Roblox {version}");
        let url = format!("{CDN}/{version}-RobloxPlayer.zip");
        let status = Command::new("curl").args(["-fL#", "--retry", "3", "-o"]).arg(&zip).arg(&url).status();
        if !status.is_ok_and(|s| s.success()) {
            return Err(format!("download of {url} failed"));
        }
        let staging = roblox.join(format!(".{version}.unpacking"));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        run(Command::new("unzip").arg("-q").arg(&zip).arg("-d").arg(&staging))?;
        if !staging.join(APP).join(BINARY_IN_APP).is_file() {
            return Err(format!("the download has no {APP}/{BINARY_IN_APP}"));
        }
        fs::rename(&staging, &target).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&zip);
        println!("installed Roblox {version}");
    }

    let current = roblox.join("current");
    let tmp = roblox.join(".current");
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&version, &tmp).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &current).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(&roblox).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("version-") && name != version {
            let _ = fs::remove_dir_all(entry.path());
            println!("removed old {name}");
        }
    }
    write_flags(config, &BTreeMap::new())
}

/// Roblox's FastFlag allowlist (cached for when roblox.com is unreachable).
fn allowlist() -> Option<Vec<String>> {
    let cache = cache_dir().join("allowlist.json");
    let fresh = fetch(SETTINGS_URL).ok().and_then(|settings| {
        let settings: Value = serde_json::from_str(&settings).ok()?;
        let encoded = settings["applicationSettings"]["DFStringAllowedPublicFlags"].as_str()?;
        let mut child = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().ok()?;
        std::io::Write::write_all(&mut child.stdin.take()?, encoded.as_bytes()).ok()?;
        let decoded = child.wait_with_output().ok()?.stdout;
        let list: Value = serde_json::from_slice(&decoded).ok()?;
        let names: Vec<String> = list["Allowed"].as_array()?.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        let _ = fs::create_dir_all(cache_dir());
        let _ = fs::write(&cache, serde_json::to_string(&names).ok()?);
        Some(names)
    });
    fresh.or_else(|| serde_json::from_str(&fs::read_to_string(&cache).ok()?).ok())
}

fn flag_string(v: &Value) -> String {
    match v {
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Writes the config's FastFlags plus `extra` (this run's `ff=`, which win) into the client.
/// Only allowlisted flags are written: Roblox ignores the others, and Starlight sets nothing else.
fn write_flags(config: &Config, extra: &BTreeMap<String, String>) -> Result<()> {
    let app = current_app();
    if !app.exists() {
        return Err("Roblox is not installed: run `starlight install`".into());
    }
    let mut flags: BTreeMap<String, String> =
        config.fflags.iter().map(|(k, v)| (k.clone(), flag_string(v))).collect();
    if temporal_upscales(config) {
        // DLSS and XeSS anti-alias better than Roblox's MSAA, which would only cost time (a config value wins).
        flags.entry("FIntDebugForceMSAASamples".into()).or_insert_with(|| "1".into());
    }
    flags.extend(extra.clone());
    match &allowlist() {
        Some(allowed) => flags.retain(|name, _| {
            let ok = allowed.contains(name);
            if !ok {
                eprintln!("warning: {name} is not on Roblox's FastFlag allowlist; skipped (Roblox would ignore it)");
            }
            ok
        }),
        None if !flags.is_empty() => {
            eprintln!("warning: allowlist unavailable (roblox.com unreachable, no cache); FastFlags skipped");
            flags.clear();
        }
        None => {}
    }
    let path = app.join(FLAGS_IN_APP);
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(&flags).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {} FastFlag(s)", flags.len());
    Ok(())
}

/// Largest IPv4 packet that reaches `host` unfragmented (DF set), by binary search.
fn probe_mtu(host: &str) -> Result<u32> {
    let fits = |mtu: u32| {
        Command::new("ping")
            .args(["-4", "-n", "-q", "-c", "2", "-i", "0.2", "-W", "1", "-M", "do", "-s"])
            .arg((mtu - 28).to_string()) // payload = MTU - 20 (IPv4) - 8 (ICMP)
            .arg(host)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if !fits(576) {
        return Err(format!("{host} does not answer ping"));
    }
    let (mut ok, mut too_big) = (576, 1501);
    while too_big - ok > 1 {
        let mid = (ok + too_big) / 2;
        if fits(mid) { ok = mid } else { too_big = mid }
    }
    Ok(ok)
}

fn mtu(config: &Config, host: Option<&str>) -> Result<u32> {
    let host = host.unwrap_or(&config.mtu_target);
    let mtu = probe_mtu(host)?;
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    fs::write(data_dir().join("mtu"), mtu.to_string()).map_err(|e| e.to_string())?;
    println!("path MTU to {host}: {mtu}");
    Ok(mtu)
}

/// Runtime environment: Starlight defaults, then the config's [env] on top.
fn runtime_env(config: &Config) -> BTreeMap<String, String> {
    let gl_cache = cache_dir().join("gl-shaders");
    let _ = fs::create_dir_all(&gl_cache);
    let _ = fs::create_dir_all(mods_dir().join("content"));
    let mut hosts: Vec<&str> = config.block_hosts.iter().map(String::as_str).collect();
    if config.block_telemetry {
        hosts.extend(TELEMETRY_HOSTS);
    }
    let mut env: BTreeMap<String, String> = [
        // NVIDIA GL: keep compiled shaders across runs, never prune them, one frame queued.
        ("__GL_SHADER_DISK_CACHE", "1".into()),
        ("__GL_SHADER_DISK_CACHE_PATH", gl_cache.display().to_string()),
        ("__GL_SHADER_DISK_CACHE_SIZE", "10737418240".into()),
        ("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1".into()),
        ("__GL_MaxFramesAllowed", "1".into()),
        ("STARLIGHT_SWAP_INTERVAL", config.swap_interval.to_string()),
        // A framework call the runtime lacks logs and returns 0 instead of stopping the game.
        ("STARLIGHT_UNRESOLVED", "log".into()),
        ("STARLIGHT_BLOCK_HOSTS", hosts.join(",")),
        // Roblox's Metal renderer on Vulkan (full effects tier); "0" falls back to its OpenGL path.
        ("STARLIGHT_METAL", if config.renderer == "gl" { "0" } else { "1" }.into()),
        ("STARLIGHT_MODS", customise::overlay()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    if config.auto_mtu
        && let Ok(mtu) = fs::read_to_string(data_dir().join("mtu"))
    {
        env.insert("STARLIGHT_MTU".into(), mtu.trim().to_owned());
    }
    if config.memory_cap_gb > 0.0 {
        env.insert("STARLIGHT_RAM_MB".into(), ((config.memory_cap_gb * 1024.0) as u64).to_string());
    }
    let a = &config.audio;
    for (k, v) in [("STARLIGHT_AUDIO_OUT", a.output.clone()), ("STARLIGHT_AUDIO_IN", a.input.clone())] {
        if !v.is_empty() {
            env.insert(k.into(), v);
        }
    }
    for (k, v) in [("STARLIGHT_AUDIO_OUT_VOLUME", a.output_volume), ("STARLIGHT_AUDIO_IN_VOLUME", a.input_volume)] {
        if v != 1.0 {
            env.insert(k.into(), v.to_string());
        }
    }
    if !a.microphone {
        env.insert("STARLIGHT_NO_MIC".into(), "1".into());
    }
    if config.customise.system_cursor {
        env.insert("STARLIGHT_SYSTEM_CURSOR".into(), "1".into());
    }
    let u = &config.upscaling;
    let scale = match u.render_scale.as_str() {
        "quality" => Some("0.6667"),
        "balanced" => Some("0.58"),
        "performance" => Some("0.5"),
        _ => None,
    };
    if let Some(scale) = scale {
        env.insert("STARLIGHT_RENDER_SCALE".into(), scale.into());
        match u.upscaler.as_str() {
            "bilinear" => {
                env.insert("STARLIGHT_UPSCALE".into(), "0".into());
            }
            "fsr3" => {
                env.insert("STARLIGHT_FSR3".into(), "1".into());
                env.insert("STARLIGHT_DLSS_SHARPNESS".into(), u.dlss_sharpness.to_string());
            }
            "dlss" => {
                env.insert("STARLIGHT_DLSS".into(), "1".into());
                env.insert("STARLIGHT_DLSS_DIR".into(), dlss_dir().display().to_string());
                env.insert("STARLIGHT_DLSS_PRESET".into(), u.dlss_preset.clone());
                env.insert("STARLIGHT_DLSS_SHARPNESS".into(), u.dlss_sharpness.to_string());
            }
            "xess" => {
                env.insert("STARLIGHT_XESS".into(), "1".into());
                env.insert("STARLIGHT_XESS_DIR".into(), xess_dir().display().to_string());
                env.insert("STARLIGHT_DLSS_SHARPNESS".into(), u.dlss_sharpness.to_string());
            }
            _ => {}
        }
        // DLSS and XeSS fall back to FSR 1 when their files are missing, so FSR's sharpness always goes along.
        env.insert("STARLIGHT_UPSCALE_SHARPNESS".into(), u.fsr_sharpness.to_string());
    }
    if u.frame_generation != "off" && temporal_upscales(config) {
        env.insert("STARLIGHT_FRAMEGEN".into(), if u.frame_generation == "fsr3" { "fsr3" } else { "1" }.into());
        env.insert("STARLIGHT_DLSS_DIR".into(), dlss_dir().display().to_string());
    }
    let o = &config.overlay;
    let stats: Vec<&str> = [("fps", o.fps), ("frametime", o.frame_time), ("server", o.server), ("memory", o.memory)]
        .into_iter().filter(|s| s.1).map(|s| s.0).collect();
    env.insert("STARLIGHT_OVERLAY_STATS".into(), stats.join(","));
    env.insert("STARLIGHT_OVERLAY_POS".into(), o.position.clone());
    env.insert("STARLIGHT_OVERLAY_KEY".into(), o.hotkey.clone());
    env.insert("STARLIGHT_REJOIN_KEY".into(), config.region.rejoin_key.clone());
    env.insert("STARLIGHT_EFFECTS".into(), config.effects.message().to_string());
    env.insert("STARLIGHT_EFFECTS_KEY".into(), config.effects.hotkey.clone());
    env.insert("STARLIGHT_OVERLAY_THEME".into(), gui::overlay_theme());
    env.extend(config.env.clone());
    env
}

/// FSR 3.1, DLSS or XeSS will upscale this run: Metal, a scene below native, one of them chosen and its files present.
fn temporal_upscales(config: &Config) -> bool {
    let u = &config.upscaling;
    config.renderer != "gl" && u.render_scale != "native"
        && (u.upscaler == "fsr3" || u.upscaler == "dlss" && dlss::installed() || u.upscaler == "xess" && xess::installed())
}

/// NVIDIA's DLSS files (the model library and our locally linked NGX shim; never shipped by Starlight).
fn dlss_dir() -> PathBuf {
    data_dir().join("dlss")
}

/// Intel's XeSS library (never shipped by Starlight).
fn xess_dir() -> PathBuf {
    data_dir().join("xess")
}

/// The runtime beside this launcher, else the one `register` recorded (the launcher copy in
/// ~/.local/bin has none beside it), else `starlight-rt` on PATH.
fn runtime_binary() -> PathBuf {
    let beside = env::current_exe().ok().and_then(|p| Some(p.parent()?.join("starlight-rt")));
    let recorded = fs::read_to_string(data_dir().join("runtime-path")).ok().map(|p| PathBuf::from(p.trim()));
    beside.into_iter().chain(recorded).find(|p| p.is_file()).unwrap_or_else(|| "starlight-rt".into())
}
/// GIO hands opaque links over as `roblox-player:///1+launchmode:…`; Roblox expects `roblox-player:1+…`.
fn normalize_uri(uri: &str) -> String {
    match uri.strip_prefix("roblox-player:") {
        Some(rest) => format!("roblox-player:{}", rest.trim_start_matches('/')),
        None => uri.to_owned(),
    }
}

/// `target`: a place ID, a roblox:// / roblox-player: URI (browser launch), or a roblox.com link.
fn is_target(arg: &str) -> bool {
    (!arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit())) || arg.starts_with("roblox://") || arg.starts_with("roblox-player:") || web_link(arg).is_some()
}
/// A roblox.com link as a deep link: share links (`/share?code=…&type=…`, e.g. private servers), game pages
/// (`/games/<placeId>/…`) and private-server links on them (`?privateServerLinkCode=…`).
fn web_link(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let rest = rest.strip_prefix("www.").unwrap_or(rest).strip_prefix("roblox.com/")?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let query: BTreeMap<&str, String> = query.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k, percent_decode(v))).collect();
    if path.trim_end_matches('/') == "share" {
        let code = query.get("code")?;
        return Some(format!("roblox://navigation/share_links?code={code}&type={}", query.get("type").map_or("Server", String::as_str)));
    }
    let place = path.strip_prefix("games/")?.split('/').next().filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))?;
    Some(match query.get("privateServerLinkCode") {
        Some(code) => format!("roblox://experiences/start?placeId={place}&linkCode={code}"),
        None => format!("roblox://experiences/start?placeId={place}"),
    })
}
/// What the client gets for `target`: a deep link (`roblox://experiences/start?...`), or nothing
/// (just open the app).
fn client_url(target: Option<&str>) -> Result<Option<String>> {
    match target {
        None => Ok(None),
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => Ok(Some(format!("roblox://experiences/start?placeId={id}"))),
        Some(uri) if uri.starts_with("roblox://") => Ok(Some(uri.to_owned())),
        Some(uri) if uri.starts_with("roblox-player:") => Ok(web_launch(&normalize_uri(uri))),
        Some(url) if web_link(url).is_some() => Ok(web_link(url)),
        Some(other) => Err(format!("not a place ID or Roblox link: {other}")),
    }
}
/// A website Play link (`roblox-player:1+launchmode:play+placelauncherurl:<PlaceLauncher.ashx
/// URL>+…`) as a deep link. The macOS client's own web-launch path wants a `gameinfo` login ticket,
/// which the site leaves out for Linux browsers; a deep link joins with the client's own login.
/// `launchmode:app` (or no game) opens the app; anything unrecognised is passed through as is.
fn web_launch(uri: &str) -> Option<String> {
    let fields: BTreeMap<&str, &str> = uri.strip_prefix("roblox-player:")?.split('+').filter_map(|f| f.split_once(':')).collect();
    let mode = fields.get("launchmode").copied().unwrap_or("play");
    let Some(launcher) = fields.get("placelauncherurl").map(|u| percent_decode(u)) else {
        return (mode != "app").then(|| uri.to_owned());
    };
    let query: BTreeMap<&str, String> = launcher
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k, percent_decode(v)))
        .collect();
    // PlaceLauncher.ashx parameters -> deep-link parameters.
    let mapping = [("placeId", "placeId"), ("gameId", "gameInstanceId"), ("linkCode", "linkCode"), ("accessCode", "accessCode"), ("userId", "userId")];
    let params: Vec<String> = mapping
        .iter()
        .filter_map(|(from, to)| query.get(from).filter(|v| !v.is_empty()).map(|v| format!("{to}={v}")))
        .collect();
    (!params.is_empty()).then(|| format!("roblox://experiences/start?{}", params.join("&")))
}
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Per-run options: `ff=Name=Value,...`, `--no-fps-cap` and `--gl`.
#[derive(Default, Debug, PartialEq, Clone)]
struct RunOptions {
    flags: BTreeMap<String, String>,
    no_fps_cap: bool,
    gl: bool,
}
fn parse_options<'a>(args: &[&'a str]) -> Result<(Vec<&'a str>, RunOptions)> {
    let (mut rest, mut opts) = (Vec::new(), RunOptions::default());
    for &a in args {
        if let Some(list) = a.strip_prefix("ff=") {
            for item in list.split(',').filter(|i| !i.trim().is_empty()) {
                let (name, value) = item.split_once('=').ok_or_else(|| format!("ff: expected Name=Value, got {item:?}"))?;
                let value = match value.trim() {
                    v if v.eq_ignore_ascii_case("true") => "True".to_owned(),
                    v if v.eq_ignore_ascii_case("false") => "False".to_owned(),
                    v => v.to_owned(),
                };
                opts.flags.insert(name.trim().to_owned(), value);
            }
        } else if a == "--no-fps-cap" {
            opts.no_fps_cap = true;
        } else if a == "--gl" {
            opts.gl = true;
        } else {
            rest.push(a);
        }
    }
    Ok((rest, opts))
}

/// The guest's home (where Roblox keeps its settings), as the runtime will see it.
fn guest_home(config: &Config) -> PathBuf {
    config.env.get("STARLIGHT_HOME").map_or_else(|| data_dir().join("home"), PathBuf::from)
}
/// Roblox's "Maximum Frame Rate" setting is the only frame cap Starlight may change: no FastFlag on
/// the allowlist touches frame rate. `--no-fps-cap` raises it for the run and remembers the old
/// value; the next launch without the option puts it back (Roblox saves the value on exit).
const UNCAPPED: &str = "9999";
fn apply_fps_cap(config: &Config, uncap: bool) -> Result<()> {
    let path = client_settings_path(config);
    let saved = data_dir().join("framerate-cap-before");
    let Ok(xml) = fs::read_to_string(&path) else {
        if uncap {
            eprintln!("--no-fps-cap: no Roblox settings yet ({}); start Roblox once first", path.display());
        }
        return Ok(());
    };
    const KEY: &str = r#"<int name="FramerateCap">"#;
    let Some(start) = xml.find(KEY).map(|i| i + KEY.len()) else { return Ok(()) };
    let end = start + xml[start..].find('<').unwrap_or(0);
    let current = xml[start..end].to_owned();
    let new = if uncap {
        if !saved.exists() {
            fs::write(&saved, &current).map_err(|e| e.to_string())?;
        }
        UNCAPPED.to_owned()
    } else {
        match fs::read_to_string(&saved) {
            Ok(before) => {
                let _ = fs::remove_file(&saved);
                before.trim().to_owned()
            }
            Err(_) => return Ok(()),
        }
    };
    if new != current {
        fs::write(&path, format!("{}{new}{}", &xml[..start], &xml[end..])).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("Roblox frame-rate cap: {current} -> {new}");
    }
    Ok(())
}

/// Starts Roblox: with the loading popup when the GUI libraries are there, else as before.
/// Pinned client settings (config `[client_pins]`) into Roblox's settings file. `--no-fps-cap` keeps its
/// FramerateCap for the run.
fn apply_client_pins(config: &Config, uncapped: bool) -> Result<()> {
    if config.client_pins.is_empty() {
        return Ok(());
    }
    let path = client_settings_path(config);
    let Ok(mut xml) = fs::read_to_string(&path) else { return Ok(()) };
    let current = client_settings::parse(&xml);
    for (name, value) in &config.client_pins {
        if uncapped && name == "FramerateCap" {
            continue;
        }
        let Some(s) = current.iter().find(|s| &s.name == name) else {
            eprintln!("pinned client setting {name}: Roblox has no such setting (skipped)");
            continue;
        };
        match client_settings::normalise(&s.kind, value).and_then(|v| client_settings::set(&xml, name, &v)) {
            Ok(x) => xml = x,
            Err(e) => eprintln!("pinned client setting {name}: {e} (skipped)"),
        }
    }
    fs::write(&path, xml).map_err(|e| format!("{}: {e}", path.display()))
}
/// Roblox's UI theme follows the desktop's (light or dark); a theme chosen in Roblox lasts until the next launch.
/// While it runs, the runtime reports theme changes to it. Skipped while Roblox runs, because it owns the file then.
fn apply_system_theme(config: &Config) {
    let path = guest_home(config).join("Library/Roblox/LocalStorage/appStorage.json");
    let Ok(storage) = fs::read_to_string(&path) else { return };
    if roblox_running() {
        return;
    }
    // The settings portal: 2 is light, 1 dark, 0 no preference. Like the runtime, anything but light counts as dark.
    let scheme = Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop", "--object-path", "/org/freedesktop/portal/desktop"])
        .args(["--method", "org.freedesktop.portal.Settings.ReadOne", "org.freedesktop.appearance", "color-scheme"])
        .output();
    let dark = !scheme.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("uint32 2"));
    if let Some(new) = client_settings::follow_system_theme(&storage, dark) {
        let tmp = path.with_extension("json.starlight");
        let written = fs::write(&tmp, new).and_then(|()| fs::set_permissions(&tmp, fs::metadata(&path)?.permissions())).and_then(|()| fs::rename(&tmp, &path));
        if let Err(e) = written {
            eprintln!("Roblox theme not set: {}: {e}", path.display());
        }
    }
}
fn client_settings_path(config: &Config) -> PathBuf {
    guest_home(config).join("Library/Roblox/GlobalBasicSettings_13.xml")
}
/// A Starlight runtime is running Roblox (any instance): Roblox rewrites its settings file when it exits.
fn roblox_running() -> bool {
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        fs::read(e.path().join("cmdline")).is_ok_and(|c| c.split(|&b| b == 0).next().is_some_and(|argv0| argv0.ends_with(b"starlight-rt")))
    })
}

/// Feral GameMode for the game's process, when libgamemode is installed and `gamemode` is on.
fn request_gamemode(pid: u32) {
    unsafe {
        let lib = libc::dlopen(c"libgamemode.so.0".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {
            return;
        }
        let f = libc::dlsym(lib, c"real_gamemode_request_start_for".as_ptr());
        if f.is_null() {
            return;
        }
        let start: unsafe extern "C" fn(libc::pid_t) -> libc::c_int = std::mem::transmute(f);
        if start(pid as libc::pid_t) != 0 {
            eprintln!("starlight: GameMode request failed (is gamemoded running?)");
        }
    }
}

fn launch(config: &Config, target: Option<&str>, opts: &RunOptions) -> Result<()> {
    if gui::init() {
        return gui::launch(config, target, opts);
    }
    let mut target = target.map(str::to_owned);
    loop {
        let cmd = prepare_launch(config, target.as_deref(), opts, &|_, _| {})?;
        match run_game(config, cmd, std::sync::Arc::new(|_| {}))? {
            Some(link) => target = Some(link), // the player took a rejoin offer
            None => return Ok(()),
        }
    }
}

/// Launch progress for the loading popup: (one-line step, detail for the verbose log).
type Progress<'a> = &'a (dyn Fn(&str, &str) + Sync);

/// Everything before the game starts: install if needed, MTU, flags, frame cap; returns the runtime command.
fn prepare_launch(config: &Config, target: Option<&str>, opts: &RunOptions, progress: Progress) -> Result<Command> {
    progress("Preparing", &format!("target: {}", target.unwrap_or("Roblox home")));
    let url = client_url(target)?;
    if let Some(u) = &url {
        progress("Preparing", &format!("deep link: {u}"));
    }
    if !current_app().exists() {
        progress("Installing Roblox", "no client installed yet: downloading the current version");
        install(config)?;
    }
    if config.auto_mtu && !data_dir().join("mtu").exists() {
        progress("Measuring network MTU", &format!("probing towards {}", config.mtu_target));
        if let Err(e) = mtu(config, None) {
            eprintln!("MTU probe skipped: {e}");
            progress("Measuring network MTU", &format!("skipped: {e}"));
        }
    }
    progress("Applying settings", &format!("{} FastFlag(s) from config, frame-rate cap", config.fflags.len() + opts.flags.len()));
    write_flags(config, &opts.flags)?;
    apply_fps_cap(config, opts.no_fps_cap)?;
    apply_client_pins(config, opts.no_fps_cap)?;
    apply_system_theme(config);
    customise::build(&config.customise, &current_app(), progress)?;
    progress("Launching the client", &format!("{} with {}", runtime_binary().display(), current_app().display()));
    let mut cmd = Command::new(runtime_binary());
    cmd.arg(current_app().join(BINARY_IN_APP)).envs(runtime_env(config));
    if opts.no_fps_cap {
        // Roblox also paces to the screen refresh it is told about (see the runtime's STARLIGHT_DISPLAY_HZ).
        cmd.env("STARLIGHT_DISPLAY_HZ", "9999");
    }
    if opts.gl {
        cmd.env("STARLIGHT_METAL", "0");
    }
    if let Some(url) = url {
        cmd.args(["--url", &url]);
    }
    // A browser starts us with no terminal: keep the output for troubleshooting.
    if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        let _ = fs::create_dir_all(cache_dir());
        if let Ok(log) = fs::File::create(cache_dir().join("last-launch.log")) {
            if let Ok(out) = log.try_clone() {
                cmd.stdout(out);
            }
            cmd.stderr(log);
        }
    }
    Ok(cmd)
}

/// Runs the game and stays beside it: follows Roblox's log for session events (server location toast and rejoin
/// offer, server history, Discord presence) and keeps the runtime's control socket (`from_runtime` gets its
/// messages, e.g. `{"first_frame": true}`). Returns when the game exits: Some(link) when the player took a rejoin
/// offer, to launch again with that link.
fn run_game(config: &Config, mut cmd: Command, from_runtime: session::OnMessage) -> Result<Option<String>> {
    let runtime_dir = env::var_os("XDG_RUNTIME_DIR").map_or_else(cache_dir, PathBuf::from);
    let socket = runtime_dir.join(format!("starlight-{}.sock", std::process::id()));
    let rejoin = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let on_message: session::OnMessage = {
        let rejoin = rejoin.clone();
        std::sync::Arc::new(move |m: Value| {
            if m["rejoin"].as_bool() == Some(true) {
                // The player took the rejoin offer: quit the game normally; we launch it again once it has exited.
                rejoin.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(c) = session::ACTIVE.lock().unwrap().as_ref() {
                    c.send(&serde_json::json!({ "quit": true }));
                }
            }
            if m["effects_key"].as_bool() == Some(true)
                && let Err(e) = effects::next()
            {
                eprintln!("starlight: effects: {e}");
            }
            from_runtime(m)
        })
    };
    let control = match session::Control::listen(&socket, on_message) {
        Ok(c) => {
            cmd.env("STARLIGHT_CONTROL", &socket);
            c
        }
        Err(e) => {
            eprintln!("starlight: control socket {}: {e} (no in-game toasts)", socket.display());
            session::Control::default()
        }
    };
    let since = std::time::SystemTime::now();
    let mut child = cmd.spawn().map_err(|e| format!("start {:?}: {e}", cmd.get_program()))?;
    *session::ACTIVE.lock().unwrap() = Some(control.clone());
    effects::new_game();
    if config.gamemode {
        request_gamemode(child.id());
    }
    let debug = cfg!(feature = "dev") && env::var_os("STARLIGHT_DEBUG_SESSION").is_some();
    let logs = guest_home(config).join("Library/Logs/Roblox");
    let s = std::cell::RefCell::new(Session::new(config, control.clone()));
    let running = || {
        s.borrow_mut().tick();
        matches!(child.try_wait(), Ok(None))
    };
    session::watch(&logs, since, running, |event| {
        let text = match &event {
            session::Event::Joining { place, job } => format!("joining place {place} (server {job})"),
            session::Event::Server { ip, port } => format!("server address {ip}:{port}"),
            session::Event::Left => "left the game".to_owned(),
        };
        eprintln!("starlight: +{:.1}s {text}", since.elapsed().map_or(0.0, |d| d.as_secs_f64()));
        if debug {
            control.toast(&text, 10.0);
        }
        s.borrow_mut().on(event);
    });
    let mut s = s.into_inner();
    s.ended();
    let _ = fs::remove_file(&socket);
    *session::ACTIVE.lock().unwrap() = None;
    let status = child.wait().map_err(|e| e.to_string())?;
    if rejoin.load(std::sync::atomic::Ordering::Relaxed) {
        let place = s.place.ok_or("rejoin: no game joined")?;
        REJOINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Ok(Some(format!("roblox://experiences/start?placeId={place}")));
    }
    REJOINS.store(0, std::sync::atomic::Ordering::Relaxed);
    if status.success() { Ok(None) } else { Err(format!("the game exited: {status}")) }
}

/// Rejoins taken in a row (the region toast words its result after one).
static REJOINS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What the launcher does with session events: server location (toast, stats panel, rejoin offer), the server
/// history and Discord presence.
struct Session<'a> {
    config: &'a Config,
    control: session::Control,
    place: Option<u64>,
    job: String,
    info: servers::Place,
    joined_at: u64,
    location: Option<String>,
    discord: Option<discord::Discord>,
    /// Last Discord (re)connect or refresh: Discord may start, or restart, while the game runs.
    discord_at: Option<std::time::Instant>,
    /// The saved effects profile, and when config.toml last changed.
    effects: Value,
    config_at: Option<std::time::SystemTime>,
}

impl<'a> Session<'a> {
    fn new(config: &'a Config, control: session::Control) -> Self {
        Session { config, control, place: None, job: String::new(), info: servers::Place::default(), joined_at: 0, location: None, discord: None, discord_at: None, effects: config.effects.message(), config_at: None }
    }

    fn on(&mut self, event: session::Event) {
        match event {
            session::Event::Joining { place, job } => {
                self.place = Some(place);
                self.job = job;
                self.info = servers::place(place).unwrap_or_default();
                self.joined_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                self.location = None;
                self.presence();
            }
            session::Event::Server { ip, .. } => {
                let Some(place) = self.place else { return };
                let geo = servers::geo(&ip, &self.config.region.geoip_url);
                servers::record(place, &self.info.name, &self.job, &ip, geo.as_ref());
                let location = geo.as_ref().map(servers::Geo::short);
                self.control.send(&serde_json::json!({ "stats": { "server": location.clone().unwrap_or_else(|| "unknown".into()) } }));
                self.location = location.clone();
                self.presence();
                if let Some(g) = &geo {
                    self.region_toast(g);
                }
                eprintln!("starlight: server in {}", location.as_deref().unwrap_or("unknown"));
            }
            session::Event::Left => {
                self.place = None;
                if let Some(d) = self.discord.as_mut() {
                    d.set_activity(None);
                }
            }
        }
    }

    fn region_toast(&self, g: &servers::Geo) {
        let r = &self.config.region;
        let mine = r.country.trim().to_ascii_uppercase();
        let far = !mine.is_empty() && g.country != mine;
        let rejoined = REJOINS.load(std::sync::atomic::Ordering::Relaxed) > 0;
        let place = g.short();
        let key = &r.rejoin_key;
        let (text, offer) = match (far, rejoined) {
            (false, false) if r.toast => (format!("Server: {place}"), false),
            (false, false) => return,
            (false, true) => (format!("Rejoined: server in {place}"), false),
            (true, false) => (format!("Server in {place}, outside {mine}. Press {key} to rejoin"), true),
            (true, true) => (format!("Still outside {mine}: {place}. Press {key} to try again"), true),
        };
        let secs = if offer { 15.0 } else { 5.0 };
        self.control.toast(&text, secs);
        if offer {
            self.control.send(&serde_json::json!({ "rejoin_offer": secs }));
        }
    }

    /// Effects changed in config.toml (by hand, or by another Starlight window) reach the game too.
    /// Every 15 s in a game: connect to Discord if it was not running yet, or refresh the activity (which also
    /// notices a Discord that went away).
    fn tick(&mut self) {
        let at = fs::metadata(config_path()).and_then(|m| m.modified()).ok();
        if at != self.config_at {
            self.config_at = at;
            match load_config() {
                Ok(c) => self.effects = c.effects.message(),
                Err(e) => eprintln!("starlight: {e}"),
            }
        }
        effects::push(&self.effects);
        if self.place.is_some() && self.discord_at.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(15)) {
            self.presence();
        }
    }

    /// Discord: the game being played (and, once known, where its server is).
    fn presence(&mut self) {
        let d = &self.config.discord;
        let Some(place) = self.place else { return };
        if !d.enabled || d.application_id.trim().is_empty() {
            return;
        }
        self.discord_at = Some(std::time::Instant::now());
        if self.discord.is_none() {
            self.discord = discord::Discord::connect(d.application_id.trim());
        }
        let name = if self.info.name.is_empty() { "Roblox".to_owned() } else { self.info.name.clone() };
        let activity = discord::activity(&name, &self.info.icon, place, &self.job, self.joined_at, self.location.as_deref(), &d.buttons);
        if let Some(c) = self.discord.as_mut()
            && !c.set_activity(Some(activity))
        {
            self.discord = None; // Discord went away; try again at the next event
        }
    }

    fn ended(&mut self) {
        if let Some(d) = self.discord.as_mut() {
            d.set_activity(None);
        }
    }
}

// ---- browser launch ---------------------------------------------------------------------------

/// URL schemes Roblox's website opens: `roblox-player:` (Play buttons) and `roblox://` (deep links).
const SCHEMES: [&str; 2] = ["roblox-player", "roblox"];
const DESKTOP_FILE: &str = "starlight-roblox.desktop";

fn applications_dir() -> PathBuf {
    data_dir().parent().map_or_else(|| PathBuf::from("."), |p| p.join("applications"))
}
/// Handlers we replaced, as "scheme=desktop-file" lines, so `unregister` can put them back.
fn previous_handlers_path() -> PathBuf {
    data_dir().join("previous-url-handlers")
}
fn desktop_entry(exe: &std::path::Path) -> String {
    // Exec quoting (Desktop Entry spec): double quotes, with \ " ` $ escaped inside.
    let quoted: String = exe.display().to_string().chars().flat_map(|c| if "\\\"`$".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    let mimes: String = SCHEMES.iter().map(|s| format!("x-scheme-handler/{s};")).collect();
    format!(
        "[Desktop Entry]\nType=Application\nName=Roblox (Starlight)\nComment=Play Roblox through Starlight\n\
         Exec=\"{quoted}\" launch %u\nTerminal=false\nNoDisplay=true\nCategories=Game;\nMimeType={mimes}\n"
    )
}
const MENU_FILE: &str = "starlight.desktop";
fn menu_entry(exe: &std::path::Path) -> String {
    let quoted: String = exe.display().to_string().chars().flat_map(|c| if "\\\"`$".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    let icon = gui::install_icon().join("starlight.svg");
    format!(
        "[Desktop Entry]\nType=Application\nName=Starlight\nGenericName=Roblox launcher\nComment=Play Roblox through Starlight\n\
         Exec=\"{quoted}\"\nIcon={}\nTerminal=false\nCategories=Game;\nStartupWMClass=starlight\n",
        icon.display()
    )
}
fn handler_of(scheme: &str) -> Option<String> {
    run(Command::new("xdg-mime").args(["query", "default", &format!("x-scheme-handler/{scheme}")]))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
/// Where `register` puts the launcher a browser runs. AppArmor setups (apparmor.d's
/// gio-launch-desktop and child-open-any profiles) only let link handlers start programs from
/// system paths and ~/.local/bin, and they check the real path, so this is a copy, not a link.
fn user_bin() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/bin")
}
fn install_launcher_copy() -> Result<PathBuf> {
    let me = env::current_exe().and_then(|p| p.canonicalize()).map_err(|e| e.to_string())?;
    let target = user_bin().join("starlight");
    if me == target {
        return Ok(target);
    }
    let runtime = runtime_binary().canonicalize().map_err(|e| format!("starlight-rt not found beside {}: {e}", me.display()))?;
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    fs::write(data_dir().join("runtime-path"), runtime.display().to_string()).map_err(|e| e.to_string())?;
    fs::create_dir_all(user_bin()).map_err(|e| e.to_string())?;
    let tmp = user_bin().join(".starlight.tmp");
    fs::copy(&me, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &target).map_err(|e| e.to_string())?; // rename: safe while a copy is running
    fs::write(data_dir().join("installed-launcher"), target.display().to_string()).map_err(|e| e.to_string())?;
    Ok(target)
}
fn register() -> Result<()> {
    let exe = install_launcher_copy()?;
    let apps = applications_dir();
    fs::create_dir_all(&apps).map_err(|e| e.to_string())?;
    fs::write(apps.join(DESKTOP_FILE), desktop_entry(&exe)).map_err(|e| e.to_string())?;
    // The app-menu entry for the launcher window (the name matches the GUI's Wayland app id).
    fs::write(apps.join(MENU_FILE), menu_entry(&exe)).map_err(|e| e.to_string())?;
    let mut previous = String::new();
    for scheme in SCHEMES {
        match handler_of(scheme) {
            Some(old) if old != DESKTOP_FILE => {
                println!("{scheme}: was {old}");
                previous += &format!("{scheme}={old}\n");
            }
            _ => {}
        }
        run(Command::new("xdg-mime").args(["default", DESKTOP_FILE, &format!("x-scheme-handler/{scheme}")]))?;
    }
    if !previous.is_empty() {
        fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        fs::write(previous_handlers_path(), previous).map_err(|e| e.to_string())?;
    }
    let _ = Command::new("update-desktop-database").arg(&apps).status();
    println!("Roblox links now open in Starlight ({}); `starlight unregister` restores the previous handlers", apps.join(DESKTOP_FILE).display());
    Ok(())
}
fn unregister() -> Result<()> {
    let previous = fs::read_to_string(previous_handlers_path()).unwrap_or_default();
    for (scheme, old) in previous.lines().filter_map(|l| l.split_once('=')) {
        run(Command::new("xdg-mime").args(["default", old, &format!("x-scheme-handler/{scheme}")]))?;
        println!("{scheme}: back to {old}");
    }
    let apps = applications_dir();
    let _ = fs::remove_file(apps.join(DESKTOP_FILE));
    let _ = fs::remove_file(apps.join(MENU_FILE));
    let _ = fs::remove_file(previous_handlers_path());
    if let Ok(copy) = fs::read_to_string(data_dir().join("installed-launcher")) {
        let _ = fs::remove_file(copy.trim());
        let _ = fs::remove_file(data_dir().join("installed-launcher"));
    }
    let _ = Command::new("update-desktop-database").arg(&apps).status();
    println!("Starlight no longer handles Roblox links");
    Ok(())
}

const USAGE: &str = "usage: starlight [launch] [PLACE_ID|LINK] [ff=Name=Value,...] [--no-fps-cap] [--gl]
       starlight <command>
  (no command)            start Roblox; with a place ID or roblox:// / roblox-player: link, join it
    ff=Name=Value,...     FastFlags for this run (allowlisted ones only)
    --no-fps-cap          lift Roblox's frame-rate cap for this run
    --gl                  use Roblox's OpenGL renderer instead of Metal for this run
  install                 install or update the macOS Roblox player
  update                  update the Roblox player, then Starlight when a newer release is out
  flags                   write FastFlags from the config into the client
  dlss                    download NVIDIA's DLSS files
  xess                    download Intel's XeSS library
  mtu [HOST]              probe the path MTU and remember it
  env                     print the runtime environment
  paths                   print config, data and cache locations
  register                open Roblox links from the browser in Starlight
  unregister              give Roblox links back to the previous handler";

/// `starlight update`, second half: Starlight itself, when a newer release is out.
fn self_update() -> Result<()> {
    let latest = update::starlight_latest()?;
    if !update::newer(&latest, update::VERSION) {
        println!("Starlight {} is up to date", update::VERSION);
        return Ok(());
    }
    println!("updating Starlight {} to {latest}", update::VERSION);
    update::update_starlight(&latest)?.iter().for_each(|w| println!("warning: {w}"));
    println!("installed Starlight {latest}");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = parse_options(&args).and_then(|(rest, opts)| load_config().map(|c| (rest, opts, c))).and_then(|(rest, opts, config)| match rest[..] {
        [] if gui::init() => gui::run(&config),
        [] | ["launch"] => launch(&config, None, &opts),
        ["launch", target] => launch(&config, Some(target), &opts),
        [target] if is_target(target) => launch(&config, Some(target), &opts),
        ["install"] => install(&config),
        ["update"] => install(&config).and_then(|()| self_update()),
        ["flags"] => write_flags(&config, &opts.flags),
        ["register"] => register(),
        ["unregister"] => unregister(),
        ["dlss"] => {
            println!("Downloading NVIDIA's DLSS SDK files. By continuing you accept NVIDIA's DLSS SDK license: {}", dlss::LICENSE_URL);
            dlss::install(&|line| println!("{line}…")).map(|()| println!("DLSS ready: choose DLSS under Settings → Upscaling."))
        }
        ["xess"] => {
            println!("Downloading Intel's XeSS library. By continuing you accept Intel's license: {}", xess::LICENSE_URL);
            xess::install(&|line| println!("{line}…")).map(|()| println!("XeSS ready: choose XeSS under Settings → Upscaling."))
        }
        ["mtu"] => mtu(&config, None).map(drop),
        ["mtu", host] => mtu(&config, Some(host)).map(drop),
        ["env"] => {
            runtime_env(&config).iter().for_each(|(k, v)| println!("{k}={v}"));
            Ok(())
        }
        ["paths"] => {
            println!("config  {}\ndata    {}\ncache   {}\nmods    {}", config_path().display(), data_dir().display(), cache_dir().display(), mods_dir().display());
            Ok(())
        }
        _ => Err(USAGE.into()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("starlight: {e}");
            // Started by a browser: no terminal shows this, so keep it where the launch log goes.
            if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                let _ = fs::create_dir_all(cache_dir());
                let _ = fs::write(cache_dir().join("last-launch.log"), format!("starlight {args:?}: {e}\n"));
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings edits on a scratch config and guest home: typed values, comments kept, pins re-applied.
    #[test]
    fn settings_edits() {
        let dir = std::env::temp_dir().join(format!("starlight-test-{}", std::process::id()));
        let home = dir.join("home");
        fs::create_dir_all(home.join("Library/Roblox")).unwrap();
        // SAFETY: the only test touching these variables.
        unsafe { env::set_var("XDG_CONFIG_HOME", dir.join("config")) };
        let xml = "<roblox><Properties>\n<int name=\"FramerateCap\">240</int>\n<bool name=\"Fullscreen\">true</bool>\n</Properties></roblox>";
        fs::write(home.join("Library/Roblox/GlobalBasicSettings_13.xml"), xml).unwrap();
        load_config().unwrap(); // writes the default config
        edit_config("env.STARLIGHT_HOME", Some(toml_edit::value(home.display().to_string()))).unwrap();

        let c = set_setting("audio.output_volume", &serde_json::json!(0.5)).unwrap();
        assert_eq!(c.audio.output_volume, 0.5);
        assert!(set_setting("audio.output_volume", &serde_json::json!(5.0)).is_err(), "out of range");
        assert!(set_setting("renderer", &serde_json::json!("dx12")).is_err(), "not a choice");
        set_setting("upscaling.upscaler", &serde_json::json!("xess")).unwrap();
        let c = set_setting("upscaling.render_scale", &serde_json::json!("quality")).unwrap();
        let env = runtime_env(&c);
        assert!(env["STARLIGHT_XESS"] == "1" && env["STARLIGHT_XESS_DIR"].ends_with("/xess") && !env.contains_key("STARLIGHT_DLSS"));
        let c = set_setting("upscaling.upscaler", &serde_json::json!("fsr3")).unwrap();
        assert!(runtime_env(&c)["STARLIGHT_FSR3"] == "1" && temporal_upscales(&c));
        assert!(!runtime_env(&c).contains_key("STARLIGHT_FRAMEGEN"), "off unless asked for");
        let c = set_setting("upscaling.frame_generation", &serde_json::json!("dlss")).unwrap();
        assert!(runtime_env(&c)["STARLIGHT_FRAMEGEN"] == "1");
        let c = set_setting("upscaling.frame_generation", &serde_json::json!("fsr3")).unwrap();
        assert!(runtime_env(&c)["STARLIGHT_FRAMEGEN"] == "fsr3");
        // A config from 0.2.0.
        let old = |v: &str| toml::from_str::<Config>(&format!("[upscaling]\nframe_generation = {v}")).map(|c| c.upscaling.frame_generation);
        assert!(old("true").unwrap() == "dlss" && old("false").unwrap() == "off" && old("3").is_err());
        let c = set_setting("upscaling.upscaler", &serde_json::json!("fsr1")).unwrap();
        assert!(!runtime_env(&c).contains_key("STARLIGHT_FRAMEGEN"), "FSR 1 has no motion vectors");
        assert!(fs::read_to_string(config_path()).unwrap().contains("# Sound devices"), "comments kept");

        // Effects profiles: saved, renamed (dots in names), deleted.
        let command = |v: Value| effects::command(&v).map(|c| c.unwrap());
        let c = command(serde_json::json!({ "op": "save", "name": "My look", "effects": { "menus": true, "sepia": 40, "hue": 0 } })).unwrap();
        assert!(c.effects.profile == "My look" && runtime_env(&c)["STARLIGHT_EFFECTS"] == r#"{"menus":true,"values":{"sepia":40.0}}"#);
        let c = command(serde_json::json!({ "op": "rename", "from": "My look", "name": "v2.0" })).unwrap();
        assert!(c.effects.profile == "v2.0" && c.effects.profiles.len() == 1 && c.effects.profiles["v2.0"].menus);
        assert!(command(serde_json::json!({ "op": "save", "name": " ", "effects": {} })).is_err(), "no name");
        let c = command(serde_json::json!({ "op": "delete", "name": "v2.0" })).unwrap();
        assert!(c.effects.profile.is_empty() && c.effects.profiles.is_empty());

        let c = edit_config("fflags.FFlagDebugSkyGray", Some(toml_edit::value(true))).unwrap();
        assert_eq!(c.fflags.get("FFlagDebugSkyGray"), Some(&Value::Bool(true)));
        let c = edit_config("fflags.FFlagDebugSkyGray", None).unwrap();
        assert!(c.fflags.is_empty());

        let c = edit_config("client_pins.FramerateCap", Some(toml_edit::value("144"))).unwrap();
        apply_client_pins(&c, false).unwrap();
        let after = fs::read_to_string(client_settings_path(&c)).unwrap();
        assert!(after.contains("<int name=\"FramerateCap\">144</int>") && after.contains("<bool name=\"Fullscreen\">true</bool>"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_links() {
        assert_eq!(web_link("https://www.roblox.com/share?code=abc123&type=Server").as_deref(), Some("roblox://navigation/share_links?code=abc123&type=Server"));
        assert_eq!(web_link("https://www.roblox.com/games/734159876/SharkBite-2").as_deref(), Some("roblox://experiences/start?placeId=734159876"));
        assert_eq!(web_link("roblox.com/games/1818?privateServerLinkCode=42").as_deref(), Some("roblox://experiences/start?placeId=1818&linkCode=42"));
        assert_eq!(web_link("https://example.com/games/1"), None);
    }

    #[test]
    fn default_config_and_flag_values() {
        assert_eq!(toml::from_str::<Config>(DEFAULT_CONFIG).unwrap(), Config::default());
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());
        assert_eq!(flag_string(&Value::Bool(true)), "True");
        assert_eq!(flag_string(&serde_json::json!(144)), "144");
        assert_eq!(flag_string(&serde_json::json!("x")), "x");
        assert_eq!(normalize_uri("roblox-player:///1+launchmode:app"), "roblox-player:1+launchmode:app");
        let play = "roblox-player:1+launchmode:play+launchtime:1+placelauncherurl:https%3A%2F%2Fwww.roblox.com%2FGame%2FPlaceLauncher.ashx%3Frequest%3DRequestGameJob%26browserTrackerId%3D7%26placeId%3D42%26gameId%3Dabc-123%26isPlayTogetherGame%3Dfalse+browsertrackerid:7";
        assert_eq!(web_launch(play).as_deref(), Some("roblox://experiences/start?placeId=42&gameInstanceId=abc-123"));
        assert_eq!(web_launch("roblox-player:1+launchmode:app"), None);
        let (rest, opts) = parse_options(&["113", "ff=DFIntTextureQualityOverride=3,FFlagDebugSkyGray=TRUE", "--no-fps-cap", "--gl"]).unwrap();
        assert_eq!(rest, ["113"]);
        assert!(opts.no_fps_cap && opts.gl);
        assert_eq!(opts.flags.get("FFlagDebugSkyGray").map(String::as_str), Some("True"));
        assert_eq!(opts.flags.get("DFIntTextureQualityOverride").map(String::as_str), Some("3"));
        assert!(parse_options(&["ff=NoValue"]).is_err());
        assert_eq!(normalize_uri("roblox-player:1+launchmode:play"), "roblox-player:1+launchmode:play");
        assert_eq!(normalize_uri("roblox://experiences/start?placeId=1"), "roblox://experiences/start?placeId=1");
        let entry = desktop_entry(std::path::Path::new("/opt/my \"games\"/starlight"));
        assert!(entry.contains("Exec=\"/opt/my \\\"games\\\"/starlight\" launch %u\n"), "{entry}");
        assert!(entry.contains("MimeType=x-scheme-handler/roblox-player;x-scheme-handler/roblox;\n"));
    }
}

//! starlight: installs, configures and launches the macOS Roblox player under starlight-rt.
//! Network and archive work shells out to curl, unzip, base64 and ping.

mod catalog;
mod client_settings;
mod customise;
mod discord;
mod dlss;
mod effects;
mod gui;
mod icons;
mod profiles;
mod proxy;
mod servers;
mod session;
mod socks;
mod studio;
mod update;
mod vault;
mod vblank;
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

# How frames reach the screen: "fifo" = vsync (even, a little later), "mailbox" = no waiting and no tearing (always the
# newest frame), "immediate" = no waiting, may tear, and more frames than the screen shows (up to Roblox's own limit).
vsync = "mailbox"

# Probe the path MTU before launch (cached; re-probe with `starlight mtu`) and hand it
# to the runtime, which caps the client's UDP datagrams to it so RakNet's own MTU
# discovery settles at once instead of losing packets to fragmentation.
# (Roblox's FastFlag allowlist has no MTU flag.)
auto_mtu = false
# Ping target for the probe. The bottleneck is almost always your own link or VPN.
mtu_target = "1.1.1.1"

# Roblox's renderer: "metal" (Metal on Vulkan, full effects) or "gl" (OpenGL, reduced tier). One run: --gl
renderer = "metal"
# The GPU that renders, by name (`starlight-rt --gpus` lists them); "" = the separate graphics card if there is one. Metal only.
gpu = ""
# How many of the CPU's cores Roblox may use, the fastest first (0 = all).
cores = 0
# Ask Feral GameMode (if installed) to optimise the system while Roblox runs.
gamemode = true
# Soft memory cap in GiB (0 = off): Roblox is told the machine has this much RAM and sizes its caches to it.
memory_cap_gb = 0
# Hard memory cap in GiB (0 = off): Roblox is killed when it uses more.
hard_memory_cap_gb = 0
# How far a controller's stick must move before it counts: 0 to 0.9.
stick_dead_zone = 0.1
# Close Roblox when you leave a game, instead of going back to its menus. Teleports within a game do not count.
close_on_leave = false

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
# "default" or "custom" (your edited cursor images); system_cursor shows the desktop's pointer instead of Roblox's own.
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
# brightness, contrast, gamma, shadows, highlights, bloom, bloom_threshold; 0 to 100: sepia, black_white, vignette,
# grain, fringes, sharpen, glow; hue in degrees, -180 to 180.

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

# A proxy for Roblox's web traffic (login, menus, downloads) and Starlight's own downloads.
[proxy]
# "off", "desktop" (follow the desktop's proxy settings) or "custom" (the address below)
mode = "off"
# "socks5://127.0.0.1:1080", "http://user:password@host:8080" (a password is kept here as plain text)
address = ""
# Game and voice traffic too. Only a SOCKS5 proxy that carries UDP can do that; with any other, games cannot connect.
game_traffic = false

# Discord Rich Presence: the game you play on your Discord profile (needs Discord running).
[discord]
enabled = true
# Discord application whose name shows on your profile: Starlight's own. Your own app's ID (discord.com/developers)
# replaces it; empty: presence off.
application_id = "1583458379677040775"
# Profile buttons: "game" (View game), "game_and_server" (also Join server, which shares your server), "none".
buttons = "game"

# The game window.
[window]
# Its title: any text; empty: the one Roblox sets.
title = "Roblox"
# Its icon: "starlight", "roblox" or "own" (a picture chosen in Settings, Appearance).
icon = "starlight"

# The launcher window and loading popup. Custom CSS: custom.css beside this file.
[launcher]
# Animations, star field, blur and glow; false makes the launcher lighter.
eye_candy = true
# Loading popup while Roblox starts: "low", "detailed" or "verbose".
loading_detail = "detailed"
# Plain `starlight` starts Roblox at once, without this window; `starlight settings` still opens it.
skip = false
# Its icon, also in the tray and the app menu: "starlight", "roblox" or "own".
icon = "starlight"

# Extra environment for the runtime; overrides Starlight's defaults (see `starlight env`).
[env]
# STARLIGHT_METAL = "0"   # Roblox's OpenGL renderer instead of Metal (one run: --gl)
"#;

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Config {
    block_telemetry: bool,
    block_hosts: Vec<String>,
    /// Up to 0.2.0: `swap_interval`, a number.
    #[serde(alias = "swap_interval", deserialize_with = "vsync")]
    vsync: String,
    auto_mtu: bool,
    mtu_target: String,
    renderer: String,
    gpu: String,
    cores: usize,
    gamemode: bool,
    memory_cap_gb: f64,
    hard_memory_cap_gb: f64,
    stick_dead_zone: f64,
    close_on_leave: bool,
    fflags: BTreeMap<String, Value>,
    audio: AudioConfig,
    client_pins: BTreeMap<String, String>,
    customise: CustomiseConfig,
    upscaling: UpscalingConfig,
    effects: effects::EffectsConfig,
    overlay: OverlayConfig,
    region: RegionConfig,
    proxy: proxy::ProxyConfig,
    discord: DiscordConfig,
    window: WindowConfig,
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
struct WindowConfig {
    title: String,
    icon: String,
}
impl Default for WindowConfig {
    fn default() -> Self {
        WindowConfig { title: "Roblox".into(), icon: "starlight".into() }
    }
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct LauncherConfig {
    eye_candy: bool,
    loading_detail: String,
    skip: bool,
    icon: String,
}
impl Default for LauncherConfig {
    fn default() -> Self {
        LauncherConfig { eye_candy: true, loading_detail: "detailed".into(), skip: false, icon: "starlight".into() }
    }
}

fn vsync<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(match toml::Value::deserialize(d)? {
        toml::Value::Integer(interval) => if interval == 0 { "mailbox" } else { "fifo" }.into(),
        toml::Value::String(s) if VSYNC.contains(&s.as_str()) => s,
        v => return Err(serde::de::Error::custom(format!("vsync: bad value {v} (one of {VSYNC:?})"))),
    })
}
const VSYNC: &[&str] = &["fifo", "mailbox", "immediate"];

// Must match DEFAULT_CONFIG (checked by the test).
impl Default for Config {
    fn default() -> Self {
        Config {
            block_telemetry: true,
            block_hosts: Vec::new(),
            vsync: "mailbox".into(),
            auto_mtu: false,
            mtu_target: "1.1.1.1".into(),
            renderer: "metal".into(),
            gpu: String::new(),
            cores: 0,
            gamemode: true,
            memory_cap_gb: 0.0,
            hard_memory_cap_gb: 0.0,
            stick_dead_zone: 0.1,
            close_on_leave: false,
            fflags: BTreeMap::new(),
            audio: AudioConfig::default(),
            client_pins: BTreeMap::new(),
            customise: CustomiseConfig::default(),
            upscaling: UpscalingConfig::default(),
            effects: effects::EffectsConfig::default(),
            overlay: OverlayConfig::default(),
            region: RegionConfig::default(),
            proxy: Default::default(),
            discord: DiscordConfig::default(),
            window: WindowConfig::default(),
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
    Whole(u64),
    Text,
    /// A proxy's address, or nothing.
    Proxy,
}
/// Settings the GUI may change.
const SETTINGS: &[(&str, Kind)] = &[
    ("block_telemetry", Kind::Bool),
    ("auto_mtu", Kind::Bool),
    ("renderer", Kind::Choice(&["metal", "gl"])),
    ("vsync", Kind::Choice(VSYNC)),
    ("gpu", Kind::Text),
    ("cores", Kind::Whole(1024)),
    ("gamemode", Kind::Bool),
    ("memory_cap_gb", Kind::Number(0.0, 1024.0)),
    ("hard_memory_cap_gb", Kind::Number(0.0, 1024.0)),
    ("stick_dead_zone", Kind::Number(0.0, 0.9)),
    ("close_on_leave", Kind::Bool),
    ("launcher.skip", Kind::Bool),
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
    ("proxy.mode", Kind::Choice(&["off", "desktop", "custom"])),
    ("proxy.address", Kind::Proxy),
    ("proxy.game_traffic", Kind::Bool),
    ("discord.enabled", Kind::Bool),
    ("discord.application_id", Kind::Text),
    ("discord.buttons", Kind::Choice(&["game", "game_and_server", "none"])),
    ("window.title", Kind::Text),
    ("window.icon", Kind::Choice(icons::CHOICES)),
    ("launcher.icon", Kind::Choice(icons::CHOICES)),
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
        ("vsync", Value::from(config.vsync.as_str())),
        ("gpu", Value::from(config.gpu.as_str())),
        ("cores", Value::from(config.cores)),
        ("gamemode", Value::from(config.gamemode)),
        ("memory_cap_gb", Value::from(config.memory_cap_gb)),
        ("hard_memory_cap_gb", Value::from(config.hard_memory_cap_gb)),
        ("stick_dead_zone", Value::from(config.stick_dead_zone)),
        ("close_on_leave", Value::from(config.close_on_leave)),
        ("launcher.skip", Value::from(l.skip)),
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
        ("proxy.mode", Value::from(config.proxy.mode.as_str())),
        ("proxy.address", Value::from(config.proxy.address.as_str())),
        ("proxy.game_traffic", Value::from(config.proxy.game_traffic)),
        ("discord.enabled", Value::from(d.enabled)),
        ("discord.application_id", Value::from(d.application_id.as_str())),
        ("discord.buttons", Value::from(d.buttons.as_str())),
        ("window.title", Value::from(config.window.title.as_str())),
        ("window.icon", Value::from(config.window.icon.as_str())),
        ("launcher.icon", Value::from(l.icon.as_str())),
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
        (Kind::Whole(hi), Value::Number(n)) if n.as_f64().is_some_and(|f| f.fract() == 0.0 && (0.0..=*hi as f64).contains(&f)) => toml_edit::value(n.as_f64().unwrap_or(0.0) as i64),
        (Kind::Text, Value::String(s)) => toml_edit::value(s.as_str()),
        (Kind::Proxy, Value::String(s)) if s.is_empty() => toml_edit::value(""),
        (Kind::Proxy, Value::String(s)) => toml_edit::value(proxy::normal(s)?),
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
    if parts == ["vsync"] {
        table.remove("swap_interval"); // its old name: both at once would be an error
    }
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
/// The settings of the profile in use.
fn config_path() -> PathBuf {
    profiles::config_file(&profiles::active(), first_config_path())
}
/// `STARLIGHT_CONFIG` names another file: the dev build keeps its own, because an older release refuses settings it does not know.
fn first_config_path() -> PathBuf {
    env::var_os("STARLIGHT_CONFIG").map_or_else(|| xdg("XDG_CONFIG_HOME", ".config").join("config.toml"), PathBuf::from)
}
/// Mods: files here mirror the client's `Contents/Resources/` (e.g. `content/sounds/ouch.ogg`); the runtime
/// hands Roblox these instead of its own. The client stays untouched.
fn mods_dir() -> PathBuf {
    profiles::dir().join("mods")
}
/// Where sockets go, and what must not reach a disk.
fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR").map_or_else(cache_dir, PathBuf::from)
}
fn current_app() -> PathBuf {
    data_dir().join("roblox/current").join(APP)
}

/// Copies of the settings beside config.toml, for when it cannot be read: the defaults (written again whenever they are
/// missing or edited) and the settings that last worked. `restore_config` keeps the unreadable file as the third.
const DEFAULTS: &str = "default.toml";
const LAST_WORKING: &str = "last-working.toml";
const BROKEN: &str = "broken.toml";
fn keep(name: &str, text: &str) {
    let path = config_path().with_extension(name);
    if fs::read_to_string(&path).ok().as_deref() != Some(text) {
        let _ = fs::write(&path, text);
    }
}
/// Puts one of the copies in place of the settings.
fn restore_config(name: &str) -> Result<()> {
    let path = config_path();
    let copy = path.with_extension(name);
    let text = fs::read_to_string(&copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    toml::from_str::<Config>(&text).map_err(|e| format!("{}: {e}", copy.display()))?;
    fs::copy(&path, path.with_extension(BROKEN)).map_err(|e| format!("{}: {e}", path.display()))?;
    fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn load_config() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&path, DEFAULT_CONFIG).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("wrote default config to {}", path.display());
    }
    keep(DEFAULTS, DEFAULT_CONFIG);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let config: Config = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    proxy::remember(&config.proxy);
    keep(LAST_WORKING, &text);
    Ok(config)
}

fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd.output().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if !out.status.success() {
        return Err(format!("{:?} failed: {}", cmd.get_program(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

fn fetch(url: &str) -> Result<String> {
    run(proxy::curl()?.args(["-fsSL", "--max-time", "20", url]))
}

/// One of Roblox's programs for the Mac.
pub struct App {
    name: &'static str,
    version_url: &'static str,
    zip: &'static str,
    bundle: &'static str,
    /// Its program, inside the bundle.
    binary: &'static str,
    /// The folder with its versions, in Starlight's data folder.
    dir: &'static str,
}
const PLAYER: App = App { name: "Roblox", version_url: VERSION_URL, zip: "RobloxPlayer.zip", bundle: APP, binary: BINARY_IN_APP, dir: "roblox" };
impl App {
    /// The version in use (`version-…`), if there is one.
    pub fn installed(&self) -> Option<String> {
        fs::read_link(data_dir().join(self.dir).join("current")).ok().map(|p| p.display().to_string())
    }
    pub fn current(&self) -> PathBuf {
        data_dir().join(self.dir).join("current").join(self.bundle)
    }
    pub fn latest(&self) -> Result<String> {
        // Only clientsettingscdn is current: setup.rbxcdn.com/mac/version still names a 2023 build (0.588).
        let url = self.version_url;
        let json = fetch(url).map_err(|e| format!("cannot reach {url} ({e}); check DNS (`resolvectl query clientsettingscdn.roblox.com`)"))?;
        let version = serde_json::from_str::<Value>(&json)
            .ok()
            .and_then(|v| v["clientVersionUpload"].as_str().map(str::to_owned))
            .ok_or_else(|| format!("no clientVersionUpload in {url}"))?;
        let version = version.trim().to_owned();
        // The version names a directory: accept only what Roblox actually publishes.
        match version.strip_prefix("version-") {
            Some(hex) if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(version),
            _ => Err(format!("unexpected client version {version:?}")),
        }
    }
}

fn install(config: &Config) -> Result<()> {
    download(&PLAYER, None)?;
    write_flags(config, &BTreeMap::new())
}
/// Installs the latest version of a program and removes the older ones. `progress` hears how far it is; without it curl shows a bar.
pub fn download(app: &App, progress: Option<&dyn Fn(&str)>) -> Result<()> {
    let version = app.latest()?;
    let versions = data_dir().join(app.dir);
    // One process at a time: the launcher window and a game it started may both want it.
    fs::create_dir_all(&versions).map_err(|e| e.to_string())?;
    let lock = fs::File::create(versions.join(".lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let target = versions.join(&version);
    if target.join(app.bundle).join(app.binary).is_file() {
        println!("{} {version} is installed", app.name);
    } else {
        let zip = cache_dir().join(format!("{version}-{}", app.zip));
        fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
        println!("downloading {} {version}", app.name);
        let url = format!("{CDN}/{version}-{}", app.zip);
        let size = progress.and_then(|_| {
            run(proxy::curl().ok()?.args(["-fsSIL", "--max-time", "20", "-o", "/dev/null", "-w", "%header{content-length}", &url])).ok()?.trim().parse::<u64>().ok()
        });
        let mut curl = proxy::curl()?;
        curl.args([if progress.is_some() { "-fsSL" } else { "-fL#" }, "--retry", "3", "-o"]).arg(&zip).arg(&url);
        let mut child = curl.spawn().map_err(|e| format!("curl: {e}"))?;
        while let (Some(progress), Ok(None)) = (progress, child.try_wait()) {
            let mb = |bytes: u64| bytes / 1_000_000;
            let of = size.map_or(String::new(), |s| format!(" of {}", mb(s)));
            progress(&format!("Downloading: {}{of} MB", mb(fs::metadata(&zip).map_or(0, |m| m.len()))));
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let status = child.wait();
        if !status.is_ok_and(|s| s.success()) {
            return Err(format!("download of {url} failed"));
        }
        if let Some(progress) = progress {
            progress("Unpacking");
        }
        let staging = versions.join(format!(".{version}.unpacking"));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        run(Command::new("unzip").arg("-q").arg(&zip).arg("-d").arg(&staging))?;
        if !staging.join(app.bundle).join(app.binary).is_file() {
            return Err(format!("the download has no {}/{}", app.bundle, app.binary));
        }
        fs::rename(&staging, &target).map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&zip);
        println!("installed {} {version}", app.name);
    }

    let current = versions.join("current");
    let tmp = versions.join(".current");
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&version, &tmp).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &current).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(&versions).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("version-") && name != version {
            let _ = fs::remove_dir_all(entry.path());
            println!("removed old {name}");
        }
    }
    Ok(())
}

/// Roblox's FastFlag allowlist (cached for when roblox.com is unreachable). Downloaded once per process: the window
/// asks at every change of a setting, and it is a large file.
fn allowlist() -> Option<Vec<String>> {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    if let Some(list) = LIST.get() {
        return Some(list.clone());
    }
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
    let list = fresh.or_else(|| serde_json::from_str(&fs::read_to_string(&cache).ok()?).ok())?;
    Some(LIST.get_or_init(|| list).clone())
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
        ("STARLIGHT_VSYNC", config.vsync.clone()),
        ("STARLIGHT_GPU", config.gpu.clone()),
        ("STARLIGHT_DEAD_ZONE", config.stick_dead_zone.to_string()),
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
    env.insert("STARLIGHT_WINDOW_TITLE".into(), config.window.title.clone());
    if let Some(icon) = icons::game_file(config) {
        env.insert("STARLIGHT_WINDOW_ICON".into(), icon.display().to_string());
    }
    env.insert("STARLIGHT_OVERLAY_THEME".into(), gui::overlay_theme());
    env.extend(config.env.clone());
    env
}

/// The CPU's cores as lists of their hardware threads, the fastest cores first (only those Starlight itself may use).
fn cores() -> Vec<Vec<usize>> {
    let mut allowed: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut allowed) };
    let mut cores: BTreeMap<String, (u64, Vec<usize>)> = BTreeMap::new();
    for cpu in (0..libc::CPU_SETSIZE as usize).filter(|&c| unsafe { libc::CPU_ISSET(c, &allowed) }) {
        let read = |file: &str| fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/{file}")).unwrap_or_default().trim().to_owned();
        let core = cores.entry(read("topology/core_cpus_list")).or_default();
        core.0 = core.0.max(read("cpufreq/cpuinfo_max_freq").parse().unwrap_or(0));
        core.1.push(cpu);
    }
    fastest_first(cores.into_values().collect())
}
// ponytail: by top clock speed. That puts performance cores before efficient ones, but on a Ryzen X3D with two chips also the
// chip without the extra cache first; ask the L3 size too if someone with one limits the cores.
fn fastest_first(mut cores: Vec<(u64, Vec<usize>)>) -> Vec<Vec<usize>> {
    cores.sort_by_key(|(speed, cpus)| (std::cmp::Reverse(*speed), cpus[0]));
    cores.into_iter().map(|c| c.1).collect()
}

/// Starts the game on `n` cores only (0: all), and has the runtime tell Roblox so.
fn limit_cores(cmd: &mut Command, n: usize) {
    use std::os::unix::process::CommandExt;
    let cores = cores();
    if n == 0 || n >= cores.len() {
        return;
    }
    cmd.env("STARLIGHT_CPUS", cores[..n].iter().flatten().count().to_string());
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    cores[..n].iter().flatten().for_each(|&cpu| unsafe { libc::CPU_SET(cpu, &mut set) });
    unsafe {
        cmd.pre_exec(move || {
            if libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
        });
    }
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

/// Where the runtime of the launcher copy `name` is written down.
fn runtime_path(name: &str) -> PathBuf {
    data_dir().join(if name == "starlight" { "runtime-path".to_owned() } else { format!("runtime-path-{name}") })
}
/// The runtime beside this launcher, else the one `register` recorded (the launcher copy in
/// ~/.local/bin has none beside it), else `starlight-rt` on PATH.
fn runtime_binary() -> PathBuf {
    let beside = env::current_exe().ok().and_then(|p| Some(p.parent()?.join("starlight-rt")));
    let me = env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_str()?.to_owned()));
    let recorded = fs::read_to_string(runtime_path(me.as_deref().unwrap_or("starlight"))).ok().map(|p| PathBuf::from(p.trim()));
    beside.into_iter().chain(recorded).find(|p| p.is_file()).unwrap_or_else(|| "starlight-rt".into())
}
/// GIO hands opaque links over as `roblox-player:///1+launchmode:…`; Roblox expects `roblox-player:1+…`.
fn normalize_uri(uri: &str) -> String {
    match uri.split_once(':') {
        Some((scheme @ ("roblox-player" | "roblox-studio"), rest)) => format!("{scheme}:{}", rest.trim_start_matches('/')),
        _ => uri.to_owned(),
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

/// Per-run options: `ff=Name=Value,...`, `--no-fps-cap`, `--gl`, `--profile NAME`, and two that Starlight gives itself: `--ask`
/// (a link from the browser: the game's profile, or a question) and `--from-window` (the launcher window waits for the popup).
#[derive(Default, Debug, PartialEq, Clone)]
struct RunOptions {
    flags: BTreeMap<String, String>,
    no_fps_cap: bool,
    gl: bool,
    profile: Option<String>,
    ask: bool,
    from_window: bool,
}
fn parse_options<'a>(args: &[&'a str]) -> Result<(Vec<&'a str>, RunOptions)> {
    let (mut rest, mut opts) = (Vec::new(), RunOptions::default());
    let mut args = args.iter().copied();
    while let Some(a) = args.next() {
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
        } else if a == "--ask" {
            opts.ask = true;
        } else if a == "--from-window" {
            opts.from_window = true;
        } else if a == "--profile" {
            opts.profile = Some(args.next().ok_or("--profile: which one?")?.to_owned());
        } else {
            rest.push(a);
        }
    }
    Ok((rest, opts))
}

/// The guest's home (where Roblox keeps its settings), as the runtime will see it.
fn guest_home(config: &Config) -> PathBuf {
    config.env.get("STARLIGHT_HOME").map_or_else(|| profiles::dir().join("home"), PathBuf::from)
}
/// Roblox's "Maximum Frame Rate" setting is the only frame cap Starlight may change: no FastFlag on
/// the allowlist touches frame rate. `--no-fps-cap` raises it for the run and remembers the old
/// value; the next launch without the option puts it back (Roblox saves the value on exit).
const UNCAPPED: &str = "9999";
fn apply_fps_cap(config: &Config, uncap: bool) -> Result<()> {
    let path = client_settings_path(config);
    let saved = profiles::dir().join("framerate-cap-before");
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
/// While it runs, the runtime reports theme changes to it.
fn apply_system_theme(config: &Config) {
    let path = guest_home(config).join("Library/Roblox/LocalStorage/appStorage.json");
    let Ok(storage) = fs::read_to_string(&path) else { return };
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
/// Roblox runs with this profile's settings: it owns the files in its home, and rewrites its settings when it exits.
fn home_in_use(config: &Config) -> bool {
    let home = guest_home(config);
    profiles::games().iter().any(|g| g.home == home)
}

/// Feral GameMode for a process, when libgamemode is installed: `real_gamemode_request_start_for` or `…_end_for`.
fn request_gamemode(request: &std::ffi::CStr, pid: u32) {
    unsafe {
        let lib = libc::dlopen(c"libgamemode.so.0".as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {
            return;
        }
        let f = libc::dlsym(lib, request.as_ptr());
        if f.is_null() {
            return;
        }
        let call: unsafe extern "C" fn(libc::pid_t) -> libc::c_int = std::mem::transmute(f);
        if call(pid as libc::pid_t) != 0 {
            eprintln!("starlight: GameMode request failed (is gamemoded running?)");
        }
    }
}

/// The place ID in a deep link; links that are only a code have none.
fn place_of(link: &str) -> Option<u64> {
    link.split(['?', '&']).find_map(|p| p.strip_prefix("placeId="))?.parse().ok()
}

/// The login a game runs with: the guest home that holds it, and its key when it has a password.
struct Login {
    home: PathBuf,
    key: Option<vault::Key>,
}
/// A question for the player: `heading` and `line`, with either `choices` (id, name, note; answered with an id), `password` (true;
/// answered with it, `error` says what was wrong with the last one), or `yes` (the button's text; answered with true). None: cancelled.
type Ask<'a> = &'a dyn Fn(Value) -> Option<Value>;

/// Everything to settle with the player before Roblox starts: the profile (a link from the browser), a login that is in use
/// already, its password. Leaves the profile active; None: cancelled.
fn settle(target: Option<&str>, opts: &RunOptions, ask: Ask) -> Result<Option<Login>> {
    let store = profiles::load()?;
    let games = profiles::games();
    if opts.ask && opts.profile.is_none() {
        let place = if store.bindings.is_empty() { None } else { client_url(target)?.and_then(|u| place_of(&u)) };
        let game = place.and_then(servers::place).unwrap_or_default();
        let bound = |id: &str| store.bindings.iter().any(|b| b.profile == id && b.universe == game.universe && b.mode != "off");
        let id = match store.pick(Some(game.universe).filter(|&u| u != 0)) {
            profiles::Pick::Start(id) => id,
            profiles::Pick::Ask(ids) => {
                let choices = ids.iter().map(|id| {
                    let home = store.login_home(id);
                    let notes = [(bound(id), "for this game"), (*id == store.default, "default"), (profiles::locked(&home), "password"), (games.iter().any(|g| g.login == home), "login in use")];
                    serde_json::json!([id, store.name(id), notes.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect::<Vec<_>>().join(" · ")])
                });
                let line = if game.name.is_empty() { "Choose who plays.".into() } else { format!("Choose who plays {}.", game.name) };
                match ask(serde_json::json!({ "heading": "Which profile?", "line": line, "choices": choices.collect::<Vec<_>>() })) {
                    Some(id) => store.find(id.as_str().unwrap_or_default())?,
                    None => return Ok(None),
                }
            }
        };
        profiles::activate(&id);
    }
    let (me, config) = (profiles::active(), load_config()?);
    let (name, home) = (store.name(&me), store.login_home(&me));
    if games.iter().any(|g| g.login == home) {
        let twice = games.iter().any(|g| g.home == guest_home(&config));
        let line = format!(
            "{} If you join a game with this one, Roblox disconnects the other.{}",
            if twice { format!("{name} is running already.") } else { format!("Another Roblox is using {name}'s login.") },
            if twice { " Both save the same Roblox settings when they close: the last one closed wins." } else { "" }
        );
        if ask(serde_json::json!({ "heading": "Same login twice", "line": line, "yes": "Start anyway" })).is_none() {
            return Ok(None);
        }
    }
    if !profiles::locked(&home) {
        return Ok(Some(Login { home, key: None }));
    }
    let mut error = "";
    loop {
        let question = serde_json::json!({ "heading": format!("{name} is locked"), "line": "Enter the password of its Roblox login.", "password": true, "error": error });
        let Some(password) = ask(question) else { return Ok(None) };
        if let Some(key) = profiles::unlock(&home, password.as_str().unwrap_or_default())? {
            profiles::seal_login(&home, &key)?;
            return Ok(Some(Login { home, key: Some(key) }));
        }
        error = "Wrong password.";
    }
}
/// `Ask` without the GUI libraries: in the terminal. With no terminal either, only the warning goes through.
fn ask_in_terminal(q: Value) -> Option<Value> {
    let text = |k: &str| q[k].as_str().unwrap_or_default().to_owned();
    eprintln!("{}: {} {}", text("heading"), text("line"), text("error"));
    if q["yes"].is_string() {
        return Some(true.into());
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return None;
    }
    let choices = q["choices"].as_array();
    choices.into_iter().flatten().enumerate().for_each(|(i, c)| eprintln!("  {}. {} {}", i + 1, c[1].as_str().unwrap_or_default(), c[2].as_str().unwrap_or_default()));
    let echo = |on: &str| drop(Command::new("stty").arg(on).status());
    let mut line = String::new();
    if q["password"] == true {
        echo("-echo");
    }
    let read = std::io::stdin().read_line(&mut line);
    if q["password"] == true {
        echo("echo");
    }
    let line = line.trim_end_matches('\n');
    match (read, choices) {
        (Err(_) | Ok(0), _) => None,
        (_, Some(c)) => c.get(line.trim().parse::<usize>().ok()?.checked_sub(1)?).map(|c| c[0].clone()),
        _ => Some(line.into()),
    }
}

/// Starts Roblox: with the loading popup when the GUI libraries are there. Returns when the game exits.
fn launch(target: Option<&str>, opts: &RunOptions) -> Result<()> {
    if gui::init() {
        return gui::launch(target, opts);
    }
    let Some(login) = settle(target, opts, &ask_in_terminal)? else { return Ok(()) };
    let config = &load_config()?;
    let mut target = target.map(str::to_owned);
    loop {
        let cmd = prepare_launch(config, target.as_deref(), opts, &login, &|_, _| {})?;
        match run_game(config, cmd, std::sync::Arc::new(|_| {}))? {
            Some(link) => target = Some(link), // the player took a rejoin offer
            None => return Ok(()),
        }
    }
}

/// Launch progress for the loading popup: (one-line step, detail for the verbose log).
type Progress<'a> = &'a (dyn Fn(&str, &str) + Sync);

/// Everything before the game starts: install if needed, MTU, flags, frame cap; returns the runtime command.
fn prepare_launch(config: &Config, target: Option<&str>, opts: &RunOptions, login: &Login, progress: Progress) -> Result<Command> {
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
    if !home_in_use(config) {
        apply_fps_cap(config, opts.no_fps_cap)?;
        apply_client_pins(config, opts.no_fps_cap)?;
        apply_system_theme(config);
    }
    customise::build(&config.customise, &current_app(), progress)?;
    progress("Launching the client", &format!("{} with {}", runtime_binary().display(), current_app().display()));
    let mut cmd = Command::new(runtime_binary());
    let env = runtime_env(config);
    cmd.arg(current_app().join(BINARY_IN_APP)).envs(proxy::game_env(&config.proxy, &env["STARLIGHT_BLOCK_HOSTS"])?).envs(env);
    let home = guest_home(config);
    cmd.env("STARLIGHT_WEB_DATA", profiles::web_data(&home, login.key.is_some())?);
    cmd.env("STARLIGHT_HOME", home).env("STARLIGHT_LOGIN", &login.home);
    if let Some(key) = &login.key {
        hand_over(&mut cmd, key)?;
    }
    if opts.no_fps_cap {
        // Roblox also paces to the screen refresh it is told about (see the runtime's STARLIGHT_DISPLAY_HZ).
        cmd.env("STARLIGHT_DISPLAY_HZ", "1000");
    }
    if opts.gl {
        cmd.env("STARLIGHT_METAL", "0");
    }
    limit_cores(&mut cmd, config.cores);
    if let Some(url) = url {
        cmd.args(["--url", &url]);
    }
    // A browser starts us with no terminal: keep the output for troubleshooting.
    if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        let _ = fs::create_dir_all(cache_dir());
        let _ = fs::remove_file(cache_dir().join("last-launch.log")); // a game still running goes on with its own
        if let Ok(log) = fs::File::create(cache_dir().join("last-launch.log")) {
            if let Ok(out) = log.try_clone() {
                cmd.stdout(out);
            }
            cmd.stderr(log);
        }
    }
    Ok(cmd)
}

/// Gives the game the key of its login through a pipe: not in its environment or arguments, which other programs can read.
fn hand_over(cmd: &mut Command, key: &vault::Key) -> Result<()> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (reader, mut writer) = std::io::pipe().map_err(|e| e.to_string())?;
    writer.write_all(key).map_err(|e| e.to_string())?;
    cmd.env("STARLIGHT_LOGIN_KEY_FD", reader.as_raw_fd().to_string());
    // Only this child inherits it.
    unsafe { cmd.pre_exec(move || if libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }) };
    Ok(())
}

/// Kills the game when it uses more than `cap` GiB (RAM and swap), after one warning in the game at nine tenths of it. True in
/// the result once it has. A thread of its own: `run_game`'s loop waits for the network now and then.
fn cap_memory(pid: u32, cap: f64, control: session::Control) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let result = killed.clone();
    if cap <= 0.0 {
        return result;
    }
    std::thread::spawn(move || {
        let mut warned = false;
        while let Some(used) = memory_of(pid) {
            if used > cap {
                killed.store(true, std::sync::atomic::Ordering::Relaxed);
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                return;
            }
            if !warned && used > cap * 0.9 {
                warned = true;
                control.toast(&format!("Memory: {used:.1} of {cap} GiB. Starlight closes Roblox at {cap}."), 10.0);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    result
}
/// RAM and swap a process uses, in GiB; None once it has exited.
fn memory_of(pid: u32) -> Option<f64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let kb = |key: &str| status.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse::<f64>().ok();
    Some((kb("VmRSS:")? + kb("VmSwap:").unwrap_or(0.0)) / (1 << 20) as f64)
}
/// How the error of a game that hit its hard memory cap starts (`gui::game_exited` shows it in a window).
const OVER_CAP: &str = "Roblox was closed: it used more than";

/// Runs the game and stays beside it: follows Roblox's log for session events (server location toast and rejoin
/// offer, server history, Discord presence) and keeps the runtime's control socket (`from_runtime` gets its
/// messages, e.g. `{"first_frame": true}`). Returns when the game exits: Some(link) when the player took a rejoin
/// offer, to launch again with that link.
fn run_game(config: &Config, mut cmd: Command, from_runtime: session::OnMessage) -> Result<Option<String>> {
    let socket = runtime_dir().join(format!("starlight-{}.sock", std::process::id()));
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
    // The launcher window shows a slider being moved here at once; what it saves comes with the settings file.
    let peers = session::serve(&session::game_socket(), |m| {
        if m["profile"] == profiles::active().as_str()
            && let Some(c) = session::ACTIVE.lock().unwrap().as_ref()
        {
            c.send(&serde_json::json!({ "effects": m["effects"] }));
        }
    });
    if let Err(e) = peers {
        eprintln!("starlight: {}: {e}", session::game_socket().display());
    }
    let since = std::time::SystemTime::now();
    let mut child = cmd.spawn().map_err(|e| format!("start {:?}: {e}", cmd.get_program()))?;
    *session::ACTIVE.lock().unwrap() = Some(control.clone());
    effects::new_game();
    // GameMode puts its client back on the cores it likes every few seconds. With a limit of the player's own, the client
    // is the launcher, which stays beside the game.
    let limited = cmd.get_envs().any(|(k, _)| k == "STARLIGHT_CPUS");
    let client = if limited { std::process::id() } else { child.id() };
    if config.gamemode {
        request_gamemode(c"real_gamemode_request_start_for", client);
    }
    let over_cap = cap_memory(child.id(), config.hard_memory_cap_gb, control.clone());
    let debug = cfg!(feature = "dev") && env::var_os("STARLIGHT_DEBUG_SESSION").is_some();
    let pid = child.id();
    let s = std::cell::RefCell::new(Session::new(config, control.clone()));
    let running = || {
        s.borrow_mut().tick();
        matches!(child.try_wait(), Ok(None))
    };
    session::watch(pid, running, |event| {
        let text = match &event {
            session::Event::Starting => "starting a game".to_owned(),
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
    let _ = fs::remove_file(session::game_socket());
    profiles::clear_web_data();
    *session::ACTIVE.lock().unwrap() = None;
    let status = child.wait().map_err(|e| e.to_string())?;
    if config.gamemode && limited {
        request_gamemode(c"real_gamemode_request_end_for", client);
    }
    if over_cap.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(format!("{OVER_CAP} {} GiB of memory, your hard memory cap.", config.hard_memory_cap_gb));
    }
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
    close_on_leave: bool,
    /// When the player left a game that is to be closed; a game asked for right after calls it off.
    left_at: Option<std::time::Instant>,
}

impl<'a> Session<'a> {
    fn new(config: &'a Config, control: session::Control) -> Self {
        Session { config, control, place: None, job: String::new(), info: servers::Place::default(), joined_at: 0, location: None, discord: None, discord_at: None, effects: config.effects.message(), config_at: None, close_on_leave: config.close_on_leave, left_at: None }
    }

    fn on(&mut self, event: session::Event) {
        self.left_at = (event == session::Event::Left && self.close_on_leave).then(std::time::Instant::now);
        match event {
            session::Event::Starting => {}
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
                Ok(c) => {
                    self.effects = c.effects.message();
                    self.close_on_leave = c.close_on_leave;
                }
                Err(e) => eprintln!("starlight: {e}"),
            }
        }
        effects::push(&self.effects);
        if self.left_at.is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(2)) {
            self.left_at = None;
            self.control.send(&serde_json::json!({ "quit": true }));
        }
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
/// Handlers we replaced, so `unregister` can put them back.
fn previous_handlers_path() -> PathBuf {
    data_dir().join("previous-url-handlers")
}
/// Exec quoting (Desktop Entry spec): double quotes, with \ " ` $ escaped inside.
fn quoted(exe: &std::path::Path) -> String {
    let inside: String = exe.display().to_string().chars().flat_map(|c| if "\\\"`$".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    format!("\"{inside}\"")
}
fn desktop_entry(exe: &std::path::Path) -> String {
    let quoted = quoted(exe);
    let mimes: String = SCHEMES.iter().map(|s| format!("x-scheme-handler/{s};")).collect();
    format!(
        "[Desktop Entry]\nType=Application\nName=Roblox (Starlight)\nComment=Play Roblox through Starlight\n\
         Exec={quoted} launch --ask %u\nIcon={}\nTerminal=false\nNoDisplay=true\nCategories=Game;\nMimeType={mimes}\n",
        icons::install(&load_config().unwrap_or_default())[1].display()
    )
}
const MENU_FILE: &str = "starlight.desktop";
fn menu_entry(exe: &std::path::Path) -> String {
    let quoted = quoted(exe);
    format!(
        "[Desktop Entry]\nType=Application\nName=Starlight\nGenericName=Roblox launcher\nComment=Play Roblox through Starlight\n\
         Exec={quoted}\nIcon={}\nTerminal=false\nCategories=Game;\nStartupWMClass=starlight\nActions=settings;\n\n\
         [Desktop Action settings]\nName=Settings\nExec={quoted} settings\n",
        icons::install(&load_config().unwrap_or_default())[0].display()
    )
}
/// Makes `entry` the program for these MIME types, and writes down in `previous` which ones they had ("type=desktop-file" lines).
fn take_over(types: &[String], entry: &str, previous: &std::path::Path) -> Result<()> {
    let mut old = String::new();
    for kind in types {
        let handler = run(Command::new("xdg-mime").args(["query", "default", kind])).unwrap_or_default().trim().to_owned();
        if !handler.is_empty() && handler != entry {
            println!("{kind}: was {handler}");
            old += &format!("{kind}={handler}\n");
        }
        run(Command::new("xdg-mime").args(["default", entry, kind]))?;
    }
    if !old.is_empty() {
        fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        fs::write(previous, old).map_err(|e| e.to_string())?;
    }
    let _ = Command::new("update-desktop-database").arg(applications_dir()).output();
    Ok(())
}
fn give_back(previous: &std::path::Path) -> Result<()> {
    for (kind, old) in fs::read_to_string(previous).unwrap_or_default().lines().filter_map(|l| l.split_once('=')) {
        // Up to 0.3.4 the lines had a scheme's bare name.
        let kind = if kind.contains('/') { kind.to_owned() } else { format!("x-scheme-handler/{kind}") };
        run(Command::new("xdg-mime").args(["default", old, &kind]))?;
        println!("{kind}: back to {old}");
    }
    let _ = fs::remove_file(previous);
    Ok(())
}
/// Where `register` puts the launcher a browser runs. AppArmor setups (apparmor.d's
/// gio-launch-desktop and child-open-any profiles) only let link handlers start programs from
/// system paths and ~/.local/bin, and they check the real path, so this is a copy, not a link.
fn user_bin() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/bin")
}
fn install_launcher_copy(name: &str) -> Result<PathBuf> {
    let me = env::current_exe().and_then(|p| p.canonicalize()).map_err(|e| e.to_string())?;
    let target = user_bin().join(name);
    if me == target {
        return Ok(target);
    }
    let runtime = runtime_binary().canonicalize().map_err(|e| format!("starlight-rt not found beside {}: {e}", me.display()))?;
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    fs::write(runtime_path(name), runtime.display().to_string()).map_err(|e| e.to_string())?;
    fs::create_dir_all(user_bin()).map_err(|e| e.to_string())?;
    let tmp = user_bin().join(format!(".{name}.tmp"));
    fs::copy(&me, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &target).map_err(|e| e.to_string())?; // rename: safe while a copy is running
    Ok(target)
}
fn register() -> Result<()> {
    let exe = install_launcher_copy("starlight")?;
    fs::write(data_dir().join("installed-launcher"), exe.display().to_string()).map_err(|e| e.to_string())?;
    let apps = applications_dir();
    fs::create_dir_all(&apps).map_err(|e| e.to_string())?;
    fs::write(apps.join(DESKTOP_FILE), desktop_entry(&exe)).map_err(|e| e.to_string())?;
    // The app-menu entry for the launcher window (the name matches the GUI's Wayland app id).
    fs::write(apps.join(MENU_FILE), menu_entry(&exe)).map_err(|e| e.to_string())?;
    take_over(&SCHEMES.map(|s| format!("x-scheme-handler/{s}")), DESKTOP_FILE, &previous_handlers_path())?;
    println!("Roblox links now open in Starlight ({}); `starlight unregister` restores the previous handlers", apps.join(DESKTOP_FILE).display());
    Ok(())
}
fn unregister() -> Result<()> {
    give_back(&previous_handlers_path())?;
    let apps = applications_dir();
    let _ = fs::remove_file(apps.join(DESKTOP_FILE));
    let _ = fs::remove_file(apps.join(MENU_FILE));
    if let Ok(copy) = fs::read_to_string(data_dir().join("installed-launcher")) {
        let _ = fs::remove_file(copy.trim());
        let _ = fs::remove_file(data_dir().join("installed-launcher"));
    }
    let _ = Command::new("update-desktop-database").arg(&apps).output();
    println!("Starlight no longer handles Roblox links");
    Ok(())
}

const USAGE: &str = "usage: starlight [launch] [PLACE_ID|LINK] [--profile NAME] [ff=Name=Value,...] [--no-fps-cap] [--gl]
       starlight <command>
  (no command)            start Roblox; with a place ID or roblox:// / roblox-player: link, join it
    ff=Name=Value,...     FastFlags for this run (allowlisted ones only)
    --no-fps-cap          lift Roblox's frame-rate cap for this run
    --gl                  use Roblox's OpenGL renderer instead of Metal for this run
  --profile NAME          use this profile, with any command (else the one picked in the window)
  settings                open the launcher window at its settings
  install                 install or update the macOS Roblox player
  update                  update the Roblox player and Studio (if installed), then Starlight when a newer release is out
  studio [FILE|PLACE_ID]  start Roblox Studio, with a place file or one of your places
  studio install          install or update Roblox Studio
  studio register         open Studio's links and place files in Starlight; `studio unregister` gives them back
  studio-mcp              Studio's MCP server on standard input and output, for `claude mcp add` and the like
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

/// The commands that start Roblox or the launcher window.
fn opens_window(command: &[&str]) -> bool {
    matches!(command, [] | ["settings"] | ["launch" | "studio", ..]) || matches!(command, [target] if is_target(target))
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // Settings that cannot be read stopped a command that opens a window (not `env`, `install`, … which scripts run).
    let mut show = false;
    let result = parse_options(&args).and_then(|(rest, opts)| {
        profiles::start(opts.profile.as_deref(), opts.ask)?;
        let config = load_config().inspect_err(|_| show = opens_window(&rest))?;
        Ok((rest, opts, config))
    }).and_then(|(rest, opts, config)| match rest[..] {
        // With Roblox running already, the window is the more useful answer than a second Roblox.
        [] if config.launcher.skip && profiles::games().is_empty() => launch(None, &opts),
        [] | ["settings"] if gui::show_open_window(rest == ["settings"], opts.profile.is_some()) => Ok(()),
        [] if gui::init() => gui::run(&config, false),
        ["settings"] if gui::init() => gui::run(&config, true),
        [] | ["launch"] => launch(None, &opts),
        ["launch", target] => launch(Some(target), &opts),
        [target] if is_target(target) => launch(Some(target), &opts),
        ["install"] => install(&config),
        ["update"] => install(&config).and_then(|()| if studio::STUDIO.installed().is_some() { studio::install(None) } else { Ok(()) }).and_then(|()| self_update()),
        ["studio"] => studio::start(config, None, &opts),
        ["studio", "install" | "update"] => studio::install(None),
        ["studio", "register"] => studio::register().map(|()| println!("Studio's links and place files now open in Starlight; `starlight studio unregister` restores the previous handlers")),
        ["studio", "unregister"] => studio::unregister(),
        ["studio", target] => studio::start(config, Some(target), &opts),
        ["studio-mcp"] => studio::mcp(&config),
        ["flags"] => write_flags(&config, &opts.flags),
        ["register"] => register(),
        ["unregister"] => unregister(),
        ["dlss"] => {
            println!("Downloading NVIDIA's DLSS SDK files. By continuing you accept NVIDIA's DLSS SDK license: {}", dlss::LICENSE_URL);
            dlss::install(&|line| println!("{line}…")).map(|()| println!("DLSS ready: choose DLSS under Settings → Graphics."))
        }
        ["xess"] => {
            println!("Downloading Intel's XeSS library. By continuing you accept Intel's license: {}", xess::LICENSE_URL);
            xess::install(&|line| println!("{line}…")).map(|()| println!("XeSS ready: choose XeSS under Settings → Graphics."))
        }
        ["mtu"] => mtu(&config, None).map(drop),
        ["mtu", host] => mtu(&config, Some(host)).map(drop),
        ["env"] => {
            runtime_env(&config).iter().for_each(|(k, v)| println!("{k}={v}"));
            Ok(())
        }
        ["paths"] => {
            println!("config  {}\ndata    {}\ncache   {}\nmods    {}", config_path().display(), profiles::dir().display(), cache_dir().display(), mods_dir().display());
            Ok(())
        }
        _ => Err(USAGE.into()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("starlight: {e}");
            // Started by a browser or the app menu: no terminal shows this, so keep it where the launch log goes.
            if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                let _ = fs::create_dir_all(cache_dir());
                let _ = fs::write(cache_dir().join("last-launch.log"), format!("starlight {args:?}: {e}\n"));
                if show && gui::init() && gui::bad_settings(e) {
                    // The settings are readable again: start over with what was asked for.
                    use std::os::unix::process::CommandExt;
                    let e = env::current_exe().map(|exe| Command::new(exe).args(&args).exec());
                    eprintln!("starlight: {e:?}");
                }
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

        let c = set_setting("window.title", &serde_json::json!("My game")).unwrap();
        assert_eq!(runtime_env(&c)["STARLIGHT_WINDOW_TITLE"], "My game");

        // Backups: the defaults come back when edited or deleted, the last working settings follow every change.
        let file = |name: &str| config_path().with_extension(name);
        let read = |name: &str| fs::read_to_string(file(name)).unwrap();
        for spoil in [|p: PathBuf| fs::write(p, "x"), |p: PathBuf| fs::remove_file(p)] {
            spoil(file(DEFAULTS)).unwrap();
            load_config().unwrap();
            assert_eq!(read(DEFAULTS), DEFAULT_CONFIG);
        }
        let good = fs::read_to_string(config_path()).unwrap();
        let bad = good.replace("[window]", "[window");
        fs::write(config_path(), &bad).unwrap();
        assert!(load_config().is_err() && read(LAST_WORKING) == good);
        restore_config(DEFAULTS).unwrap();
        assert!(load_config().unwrap() == Config::default() && read(BROKEN) == bad);
        fs::write(config_path(), &bad).unwrap();
        fs::write(file(LAST_WORKING), &good).unwrap();
        restore_config(LAST_WORKING).unwrap();
        assert_eq!(load_config().unwrap().window.title, "My game");

        // Vsync, under its old name first (0.2.0).
        let old = |v: &str| toml::from_str::<Config>(&format!("swap_interval = {v}")).map(|c| c.vsync);
        assert!(old("0").unwrap() == "mailbox" && old("1").unwrap() == "fifo" && toml::from_str::<Config>("vsync = \"off\"").is_err());
        let text = fs::read_to_string(config_path()).unwrap().replace("vsync = \"mailbox\"", "swap_interval = 1");
        fs::write(config_path(), text).unwrap();
        assert_eq!(runtime_env(&load_config().unwrap())["STARLIGHT_VSYNC"], "fifo");
        assert_eq!(set_setting("vsync", &serde_json::json!("immediate")).unwrap().vsync, "immediate");

        // Cores: whole numbers only; the fastest first, both threads of each.
        assert!(set_setting("cores", &serde_json::json!(2.5)).is_err() && set_setting("cores", &serde_json::json!(2)).unwrap().cores == 2);
        assert_eq!(fastest_first(vec![(3, vec![0]), (5, vec![2, 3]), (5, vec![4, 5]), (3, vec![1])]), [vec![2, 3], vec![4, 5], vec![0], vec![1]]);
        let mut cmd = Command::new("nproc");
        limit_cores(&mut cmd, 1);
        assert_eq!(String::from_utf8(cmd.output().unwrap().stdout).unwrap().trim(), cores()[0].len().to_string());

        // The hard memory cap: a program that eats memory (at most 1 GB should this fail) is killed soon after 50 MB.
        let mut hog = Command::new("sh").args(["-c", "ulimit -v 1000000; exec tail /dev/zero"]).stderr(Stdio::null()).spawn().unwrap();
        let over = cap_memory(hog.id(), 0.05, session::Control::default());
        let status = hog.wait().unwrap();
        assert!(over.load(std::sync::atomic::Ordering::Relaxed) && std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL), "{status}");
        assert!(memory_of(std::process::id()).unwrap() > 0.001 && memory_of(u32::MAX).is_none());

        // Leaving closes the game two seconds later, unless another one was asked for; a teleport is a second Joining.
        let c = set_setting("close_on_leave", &serde_json::json!(true)).unwrap();
        let mut s = Session::new(&c, session::Control::default());
        s.on(session::Event::Left);
        assert!(s.left_at.is_some());
        s.on(session::Event::Starting);
        assert!(s.left_at.is_none());
        s.close_on_leave = false;
        s.on(session::Event::Left);
        assert!(s.left_at.is_none());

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
        assert_eq!(place_of("roblox://experiences/start?placeId=1818&linkCode=42"), Some(1818));
        assert_eq!(place_of("roblox://navigation/share_links?code=abc123&type=Server"), None);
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
        assert!(parse_options(&["ff=NoValue"]).is_err() && parse_options(&["--profile"]).is_err());
        let (rest, opts) = parse_options(&["--profile", "My alt", "launch", "--ask", "113"]).unwrap();
        assert!(rest == ["launch", "113"] && opts.ask && opts.profile.as_deref() == Some("My alt"));
        assert_eq!(normalize_uri("roblox-player:1+launchmode:play"), "roblox-player:1+launchmode:play");
        assert_eq!(normalize_uri("roblox://experiences/start?placeId=1"), "roblox://experiences/start?placeId=1");
        let entry = desktop_entry(std::path::Path::new("/opt/my \"games\"/starlight"));
        assert!(entry.contains("Exec=\"/opt/my \\\"games\\\"/starlight\" launch --ask %u\n"), "{entry}");
        assert!(entry.contains("MimeType=x-scheme-handler/roblox-player;x-scheme-handler/roblox;\n"));
    }
}

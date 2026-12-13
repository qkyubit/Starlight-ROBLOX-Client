//! starlight: installs, configures and launches the macOS Roblox player under starlight-rt.
//! Network and archive work shells out to curl, unzip, base64 and ping.

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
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

# FastFlags for ClientAppSettings.json. Roblox ignores flags missing from its allowlist;
# `starlight flags` lists those.
[fflags]
# FIntTargetRefreshRate = 144

# Extra environment for the runtime; overrides Starlight's defaults (see `starlight env`).
[env]
"#;

#[derive(Deserialize, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Config {
    block_telemetry: bool,
    block_hosts: Vec<String>,
    swap_interval: i32,
    auto_mtu: bool,
    mtu_target: String,
    fflags: BTreeMap<String, Value>,
    env: BTreeMap<String, String>,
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
            fflags: BTreeMap::new(),
            env: BTreeMap::new(),
        }
    }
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
    write_flags(config)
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

fn write_flags(config: &Config) -> Result<()> {
    let app = current_app();
    if !app.exists() {
        return Err("Roblox is not installed: run `starlight install`".into());
    }
    let flags: BTreeMap<String, String> =
        config.fflags.iter().map(|(k, v)| (k.clone(), flag_string(v))).collect();
    match &allowlist() {
        Some(allowed) => {
            for name in flags.keys().filter(|n| !allowed.contains(n)) {
                eprintln!("warning: {name} is not allowlisted; Roblox ignores it");
            }
        }
        None => eprintln!("warning: allowlist unavailable (roblox.com unreachable); flags not checked"),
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
        ("STARLIGHT_BLOCK_HOSTS", hosts.join(",")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    if config.auto_mtu
        && let Ok(mtu) = fs::read_to_string(data_dir().join("mtu"))
    {
        env.insert("STARLIGHT_MTU".into(), mtu.trim().to_owned());
    }
    env.extend(config.env.clone());
    env
}

fn runtime_binary() -> PathBuf {
    let beside = env::current_exe().ok().and_then(|p| Some(p.parent()?.join("starlight-rt")));
    beside.filter(|p| p.is_file()).unwrap_or_else(|| "starlight-rt".into())
}

/// `target`: a place ID, or a roblox:// / roblox-player: URI (browser launch).
fn launch(config: &Config, target: Option<&str>) -> Result<()> {
    let url = match target {
        None => None,
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            Some(format!("roblox://experiences/start?placeId={id}"))
        }
        Some(uri) if uri.starts_with("roblox://") || uri.starts_with("roblox-player:") => Some(uri.to_owned()),
        Some(other) => return Err(format!("not a place ID or Roblox URI: {other}")),
    };
    if !current_app().exists() {
        install(config)?;
    }
    if config.auto_mtu
        && !data_dir().join("mtu").exists()
        && let Err(e) = mtu(config, None)
    {
        eprintln!("MTU probe skipped: {e}");
    }
    write_flags(config)?;
    let mut cmd = Command::new(runtime_binary());
    cmd.arg(current_app().join(BINARY_IN_APP)).envs(runtime_env(config));
    if let Some(url) = url {
        cmd.args(["--url", &url]);
    }
    let error = cmd.exec(); // only returns on failure
    Err(format!("exec {:?}: {error}", cmd.get_program()))
}

const USAGE: &str = "usage: starlight <command>
  install | update        install or update the macOS Roblox player
  launch [PLACE_ID|URI]   start Roblox (optionally joining a place)
  flags                   write FastFlags from the config into the client
  mtu [HOST]              probe the path MTU and remember it
  env                     print the runtime environment
  paths                   print config, data and cache locations";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = load_config().and_then(|config| match args[..] {
        ["install" | "update"] => install(&config),
        ["launch"] => launch(&config, None),
        ["launch", target] => launch(&config, Some(target)),
        ["flags"] => write_flags(&config),
        ["mtu"] => mtu(&config, None).map(drop),
        ["mtu", host] => mtu(&config, Some(host)).map(drop),
        ["env"] => {
            runtime_env(&config).iter().for_each(|(k, v)| println!("{k}={v}"));
            Ok(())
        }
        ["paths"] => {
            println!("config  {}\ndata    {}\ncache   {}", config_path().display(), data_dir().display(), cache_dir().display());
            Ok(())
        }
        _ => Err(USAGE.into()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("starlight: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_and_flag_values() {
        assert_eq!(toml::from_str::<Config>(DEFAULT_CONFIG).unwrap(), Config::default());
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());
        assert_eq!(flag_string(&Value::Bool(true)), "True");
        assert_eq!(flag_string(&serde_json::json!(144)), "144");
        assert_eq!(flag_string(&serde_json::json!("x")), "x");
    }
}

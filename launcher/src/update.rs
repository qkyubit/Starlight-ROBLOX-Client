//! Update checks and updates: the Roblox client (Roblox's CDN, installed by `install`) and Starlight itself (the
//! latest GitHub release, installed by the release's own install.sh).
use crate::{Result, data_dir, run, runtime_binary};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const REPO: &str = "qkyubit/Starlight-ROBLOX-Client";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The installed Roblox version (`version-…`, the target of `roblox/current`).
pub fn roblox_installed() -> Option<String> {
    std::fs::read_link(data_dir().join("roblox/current")).ok().map(|p| p.display().to_string())
}

/// The newest Starlight release ("0.1.1"), read from where /releases/latest redirects (no GitHub API limits).
pub fn starlight_latest() -> Result<String> {
    let url = format!("https://github.com/{REPO}/releases/latest");
    let to = run(crate::proxy::curl()?.args(["-fsSIL", "--max-time", "10", "-o", "/dev/null", "-w", "%{url_effective}", &url]))?;
    let tag = to.trim().rsplit('/').next().unwrap_or_default();
    let version = tag.strip_prefix('v').unwrap_or(tag);
    parse(version).map(|_| version.to_owned()).ok_or_else(|| format!("no release found at {url}"))
}

fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.split('.').map(|p| p.parse().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}
/// True when release `latest` is newer than `current`.
pub fn newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(a), Some(b)) if a > b)
}

/// The release install this launcher belongs to (~/.local/lib/starlight), found through its runtime. None for
/// development builds, which update with git.
pub fn release_dir() -> Option<PathBuf> {
    let dir = runtime_binary().canonicalize().ok()?.parent()?.parent()?.to_path_buf();
    (dir.join("install.sh").is_file() && dir.join("VERSION").is_file()).then_some(dir)
}

/// Installs Starlight `version` with the installer the current release ships: it downloads the release, checks
/// its SHA-256 and swaps it in (settings, mods and the Roblox login stay). Without a terminal it asks nothing;
/// its warnings (packages a new release needs) come back for the user to see.
pub fn update_starlight(version: &str) -> Result<Vec<String>> {
    let dir = release_dir().ok_or("this is a development build: update it with git")?;
    let mut cmd = Command::new("sh");
    cmd.arg(dir.join("install.sh")).env("STARLIGHT_VERSION", version).envs(crate::proxy::own_env()?).stdin(Stdio::null());
    // A session of its own has no controlling terminal, so the installer cannot stop to ask on one.
    unsafe { cmd.pre_exec(|| (libc::setsid() != -1).then_some(()).ok_or_else(std::io::Error::last_os_error)) };
    let out = cmd.output().map_err(|e| format!("cannot run the installer: {e}"))?;
    let text = plain(&String::from_utf8_lossy(&out.stderr));
    let lines = |tag: &str| text.lines().filter_map(|l| l.strip_prefix(tag)).map(|l| l.trim().to_owned()).collect::<Vec<_>>();
    if !out.status.success() {
        return Err(lines("error:").pop().unwrap_or_else(|| format!("the installer failed ({})", out.status)));
    }
    Ok(lines("warning:"))
}

/// Text without terminal colour codes (ESC [ … m).
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            chars.by_ref().find(|&c| c == 'm');
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_installer_output() {
        assert!(newer("0.1.1", "0.1.0") && newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.0"));
        assert!(!newer("0.1.0", "0.1.0") && !newer("0.0.9", "0.1.0") && !newer("0.1", "0.0.1") && !newer("x", "0.1.0"));
        assert_eq!(plain("\x1b[1;33mwarning:\x1b[0m skipped"), "warning: skipped");
    }
}

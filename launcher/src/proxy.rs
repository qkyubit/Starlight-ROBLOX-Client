//! `[proxy]`: Roblox and Starlight's own downloads through a proxy, the user's own or the desktop's. curl reads it from
//! the environment, in Roblox and here; the runtime hands it to web pages and, if asked, sends game traffic through it.
use crate::{Result, run, socks};
use serde::Deserialize;
use std::ffi::{CStr, c_char, c_void};
use std::process::Command;
use std::sync::Mutex;

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ProxyConfig {
    pub mode: String,
    pub address: String,
    pub game_traffic: bool,
}
impl Default for ProxyConfig {
    fn default() -> Self {
        ProxyConfig { mode: "off".into(), address: String::new(), game_traffic: false }
    }
}

/// What stands for "Roblox" where one address must.
const SITE: &str = "https://apis.roblox.com/";

/// The settings read last: downloads happen in places that have no config at hand.
static CURRENT: Mutex<Option<ProxyConfig>> = Mutex::new(None);
pub fn remember(c: &ProxyConfig) {
    *CURRENT.lock().unwrap() = Some(c.clone());
}

/// The proxy to use as `scheme://[user:password@]host:port`; None: none is set.
fn resolve(c: &ProxyConfig) -> Result<Option<String>> {
    match c.mode.as_str() {
        "custom" if c.address.is_empty() => Err("no proxy address is set: Settings → Network → Address".into()),
        "custom" => normal(&c.address).map(Some),
        // ponytail: one proxy for everything; a desktop script (PAC) that picks one per site is asked about one site.
        "desktop" => {
            // KDE keeps its SOCKS proxy apart and names it only for addresses of that kind.
            for url in [SITE, "socks://apis.roblox.com/"] {
                let found = desktop(url).ok_or("the desktop's proxy settings cannot be read (GLib's libgio is missing)")?;
                if !found.starts_with("direct:") {
                    return normal(&found).map(Some);
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}
/// An address as typed, in one form. `socks5h` (names resolved by the proxy) is what we mean by socks5.
pub fn normal(text: &str) -> Result<String> {
    let (scheme, rest) = text.trim().split_once("://").unwrap_or(("http", text.trim()));
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "socks" | "socks5" | "socks5h" => "socks5",
        "http" => "http",
        other => return Err(format!("{other}:// proxies are not supported: use http or socks5")),
    };
    let rest = rest.trim_end_matches('/');
    let host = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    let good = host.rsplit_once(':').is_some_and(|(h, port)| !h.is_empty() && !h.ends_with(':') && port.parse::<u16>().is_ok_and(|p| p > 0));
    if !good || rest.contains(|c: char| c.is_whitespace() || c.is_control() || "/?#".contains(c)) {
        return Err("a proxy address looks like socks5://127.0.0.1:1080 or http://user:password@host:8080".into());
    }
    Ok(format!("{scheme}://{rest}"))
}
/// The desktop's proxy for `url`, as GLib finds it (GNOME's settings, KDE's through libproxy, scripts). None: no GLib.
fn desktop(url: &str) -> Option<String> {
    let url = std::ffi::CString::new(url).ok()?;
    unsafe {
        let lib = libc::dlopen(c"libgio-2.0.so.0".as_ptr(), libc::RTLD_NOW);
        let find = |name: &CStr| Some(libc::dlsym(lib, name.as_ptr())).filter(|p| !lib.is_null() && !p.is_null());
        let resolver: extern "C" fn() -> *mut c_void = std::mem::transmute(find(c"g_proxy_resolver_get_default")?);
        let lookup: extern "C" fn(*mut c_void, *const c_char, *mut c_void, *mut c_void) -> *mut *mut c_char = std::mem::transmute(find(c"g_proxy_resolver_lookup")?);
        let free: extern "C" fn(*mut *mut c_char) = std::mem::transmute(find(c"g_strfreev")?);
        let list = lookup(resolver(), url.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut());
        if list.is_null() {
            return None;
        }
        let first = (!(*list).is_null()).then(|| CStr::from_ptr(*list).to_string_lossy().into_owned());
        free(list);
        first
    }
}

/// For curl and what else reads these variables; names are left to the proxy to resolve.
fn variables(proxy: &str) -> impl Iterator<Item = (&'static str, String)> {
    let url = proxy.replacen("socks5:", "socks5h:", 1);
    ["http_proxy", "https_proxy", "all_proxy"].into_iter().map(move |k| (k, url.clone()))
}
/// curl, through the proxy of the settings.
pub fn curl() -> Result<Command> {
    let mut cmd = Command::new("curl");
    cmd.envs(own_env()?);
    Ok(cmd)
}
/// The variables for a program that downloads for Starlight.
pub fn own_env() -> Result<Vec<(&'static str, String)>> {
    let current = CURRENT.lock().unwrap().clone().unwrap_or_default();
    Ok(resolve(&current)?.map(|p| variables(&p).collect()).unwrap_or_default())
}

/// What the runtime gets. A proxy resolves names itself, so `blocked` hosts must not go to one (a proxy from the user's
/// environment included): they stay with the runtime, which refuses them.
pub fn game_env(c: &ProxyConfig, blocked: &str) -> Result<Vec<(&'static str, String)>> {
    let old = ["no_proxy", "NO_PROXY"].iter().find_map(|k| std::env::var(k).ok());
    let direct: Vec<&str> = [old.as_deref().unwrap_or_default(), "localhost,127.0.0.1,::1", blocked].into_iter().filter(|s| !s.is_empty()).collect();
    let mut env = vec![("no_proxy", direct.join(","))];
    if let Some(p) = resolve(c)? {
        env.extend(variables(&p));
        if c.game_traffic {
            env.push(("STARLIGHT_PROXY_UDP", "1".into()));
        }
        env.push(("STARLIGHT_PROXY", p));
    }
    Ok(env)
}

/// Settings → Network → Test.
pub fn test(c: &ProxyConfig) -> Result<String> {
    let Some(p) = resolve(c)? else {
        return Err("your desktop sets no proxy: Roblox connects directly".into());
    };
    let (scheme, rest) = p.split_once("://").unwrap_or_default();
    let shown = format!("{scheme}://{}", rest.rsplit_once('@').map_or(rest, |(_, h)| h)); // never the password
    // Any answer counts. Roblox's own servers are asked, not its CDN: they refuse the addresses of some proxies.
    let out = run(Command::new("curl").envs(variables(&p)).args(["-sS", "--max-time", "10", "-o", "/dev/null", "-w", "%{time_total}", SITE]));
    let time: f64 = out
        .map_err(|e| match e.rsplit("curl: ").next().unwrap_or(&e) {
            tls if tls.starts_with("(35)") => format!("{shown} works, but Roblox hangs up on it. It probably refuses this proxy's address: try another one"),
            other => format!("{shown}: {other}"),
        })?
        .trim()
        .parse()
        .unwrap_or(0.0);
    let web = format!("{shown} works: Roblox answered in {time:.2} s");
    if !c.game_traffic {
        return Ok(web);
    }
    carries_udp(&p).map(|()| format!("{web}, and it carries game traffic")).map_err(|e| format!("{web}, but game traffic fails: {e}"))
}
/// Sends a DNS question to 1.1.1.1 through it and waits for the answer.
fn carries_udp(proxy: &str) -> std::result::Result<(), String> {
    let ask = || -> std::io::Result<bool> {
        let relay = socks::associate(proxy)?;
        let socket = std::net::UdpSocket::bind(if relay.addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        socket.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
        let (head, n) = socks::header(([1, 1, 1, 1], 53).into());
        let question = b"\x53\x4c\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x06roblox\x03com\x00\x00\x01\x00\x01";
        let mut answer = [0; 1500];
        for _ in 0..2 {
            socket.send_to(&[&head[..n], question].concat(), relay.addr)?;
            if let Ok(n) = socket.recv(&mut answer) {
                return Ok(socks::sender(&answer[..n]).is_some_and(|(_, at)| answer[at..n].starts_with(&question[..2])));
            }
        }
        Ok(false)
    };
    match ask() {
        Ok(true) => Ok(()),
        Ok(false) => Err("it accepts UDP, but nothing comes back".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_environment() {
        for (typed, meant) in [
            ("127.0.0.1:8080", "http://127.0.0.1:8080"),
            (" SOCKS5h://me:p%40ss@proxy.example:1080/ ", "socks5://me:p%40ss@proxy.example:1080"),
            ("socks://[::1]:9050", "socks5://[::1]:9050"),
        ] {
            assert_eq!(normal(typed).as_deref(), Ok(meant));
        }
        for bad in ["", "host", "host:", ":1080", "host:0", "host:99999", "ftp://host:21", "https://host:443", "socks4://host:1080", "http://host:80/path", "a b:80"] {
            assert!(normal(bad).is_err(), "{bad}");
        }
        let c = |mode: &str, address: &str, game_traffic| ProxyConfig { mode: mode.into(), address: address.into(), game_traffic };
        let get = |env: &[(&str, String)], k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let env = game_env(&c("custom", "socks5://h:1", true), "metrics.roblox.com").unwrap();
        assert_eq!(get(&env, "https_proxy").as_deref(), Some("socks5h://h:1"));
        assert_eq!(get(&env, "STARLIGHT_PROXY").as_deref(), Some("socks5://h:1"));
        assert!(get(&env, "STARLIGHT_PROXY_UDP").is_some());
        let env = game_env(&c("off", "socks5://h:1", true), "metrics.roblox.com").unwrap();
        assert!(get(&env, "https_proxy").is_none() && get(&env, "STARLIGHT_PROXY_UDP").is_none());
        assert!(get(&env, "no_proxy").unwrap().ends_with(",metrics.roblox.com"), "telemetry never goes to a proxy");
        assert!(game_env(&c("custom", "", false), "").is_err(), "never silently direct");
    }
}
